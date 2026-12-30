//! 网易云音乐纯 Rust 客户端（eapi 协议）。
//!
//! 在后台线程里负责扫码登录、持久化会话、每日推荐、歌单实时刷新、红心同步、
//! 全站搜歌、播放地址与双语歌词。主界面通过通道收发消息，不阻塞画面。

use crate::{library::{Playlist, Song}, settings::Quality};
use aes::{Aes128, cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray}};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, mpsc::{Receiver, Sender, channel}},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const DAILY_ID: &str = "__daily__";

const EAPI_KEY: &[u8; 16] = b"e82ckenh8dichen8";
const EAPI_HOST: &str = "https://interface3.music.163.com";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36";
const AUTO_SYNC_INTERVAL: Duration = Duration::from_secs(60);

/// 二维码点阵（边长 × 边长，true = 黑块）
#[derive(Debug, Clone, PartialEq)]
pub struct QrMatrix {
    pub width: usize,
    pub cells: Vec<bool>,
}

impl QrMatrix {
    pub fn from_url(url: &str) -> Option<Self> {
        let code = qrcode::QrCode::new(url.as_bytes()).ok()?;
        let width = code.width();
        let cells = code.into_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect();
        Some(Self { width, cells })
    }
}

/// 解析出的歌曲播放链接
#[derive(Debug, Clone)]
pub struct TrackUrl {
    pub url: String,
    pub trial: bool,
}

/// 网易云返回的歌词（原文 + 可选中文翻译）
#[derive(Debug, Clone)]
pub struct NeteaseLyric {
    pub main: String,
    pub trans: Option<String>,
}

/// 发给网易云后台线程的指令
#[derive(Debug)]
pub enum Command {
    /// 开始或刷新扫码登录
    StartQr,
    /// 退出登录并清除本地会话
    Logout,
    /// 刷新歌单目录，并优先重新拉取当前正在看的歌单
    Refresh { active: Option<String>, silent: bool },
    /// 强制重新拉取某一个歌单（忽略已加载缓存）
    RefreshPlaylist(String),
    /// 按需加载某个还没读取过的歌单
    LoadPlaylist(String),
    /// 红心收藏或取消（会自动刷新“我喜欢的音乐”歌单）
    Like { db: i64, liked: bool },
    /// 网易云全站搜歌
    Search(String),
}

/// 网易云后台线程回报给主界面的消息
#[derive(Debug)]
pub enum Event {
    QrReady(QrMatrix),
    QrScanned { nickname: String },
    LoggedIn { nickname: String },
    LoggedOut,
    Playlists(Vec<Playlist>),
    Songs { playlist: String, songs: Vec<Song> },
    SearchResults { query: String, songs: Vec<Song> },
    Error(String),
    Notice(String),
}

/// 跨线程共享的会话状态（音频引擎和歌词线程也要带 Cookie 请求）
#[derive(Clone)]
pub struct Session {
    inner: Arc<Mutex<CookieJar>>,
}

struct CookieJar {
    cookies: HashMap<String, String>,
    device_id: String,
    uid: Option<i64>,
    nickname: Option<String>,
}

impl CookieJar {
    fn new() -> Self {
        let mut cookies = HashMap::new();
        cookies.insert("os".into(), "pc".into());
        cookies.insert("appver".into(), "3.0.18.203152".into());
        cookies.insert("channel".into(), "netease".into());
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_nanos());
        let device_id = format!("{:032X}", md5::compute(format!("tuns-{seed}")));
        cookies.insert("deviceId".into(), device_id.clone());
        Self { cookies, device_id, uid: None, nickname: None }
    }

    fn cookie_header(&self) -> String {
        self.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
    }

    fn apply_set_cookies(&mut self, values: &[String]) {
        for raw in values {
            if let Some(pair) = raw.split(';').next()
                && let Some((name, val)) = pair.split_once('=')
            {
                let (name, val) = (name.trim(), val.trim());
                if !name.is_empty() && !val.is_empty() {
                    self.cookies.insert(name.into(), val.into());
                }
            }
        }
    }

    fn has_login(&self) -> bool {
        self.cookies.get("MUSIC_U").is_some_and(|v| !v.is_empty())
    }
}

impl Session {
    pub fn load() -> Self {
        let mut jar = CookieJar::new();
        if let Some(path) = session_path()
            && let Ok(text) = std::fs::read_to_string(path)
            && let Ok(value) = serde_json::from_str::<Value>(&text)
        {
            if let Some(dev) = value["device_id"].as_str().filter(|s| !s.is_empty()) {
                jar.device_id = dev.into();
                jar.cookies.insert("deviceId".into(), dev.into());
            }
            if let Some(map) = value["cookies"].as_object() {
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        jar.cookies.insert(k.clone(), s.into());
                    }
                }
            }
            jar.uid = value["uid"].as_i64();
            jar.nickname = value["nickname"].as_str().map(Into::into);
        }
        Self { inner: Arc::new(Mutex::new(jar)) }
    }

    fn save(&self) {
        let Some(path) = session_path() else { return };
        let jar = self.inner.lock().unwrap();
        let data = json!({
            "device_id": jar.device_id,
            "uid": jar.uid,
            "nickname": jar.nickname,
            "cookies": jar.cookies,
        });
        let _ = path.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(path, data.to_string());
    }

    fn clear(&self) {
        {
            let mut jar = self.inner.lock().unwrap();
            let dev = jar.device_id.clone();
            *jar = CookieJar::new();
            jar.device_id = dev.clone();
            jar.cookies.insert("deviceId".into(), dev);
        }
        if let Some(path) = session_path() {
            let _ = std::fs::remove_file(path);
        }
    }

    pub fn has_login(&self) -> bool {
        self.inner.lock().unwrap().has_login()
    }

    /// 请求一首歌的真实播放地址（由音频引擎线程调用）
    pub fn track_url(&self, db: i64, quality: Quality) -> Result<Option<TrackUrl>, String> {
        let agent = make_agent(15);
        let body = json!({
            "ids": format!("[{db}]"),
            "level": quality.level(),
            "encodeType": quality.encode_type(),
        });
        let value = post_eapi(&agent, self, "/api/song/enhance/player/url/v1", body)?;
        let Some(item) = value["data"].as_array().and_then(|arr| arr.first()) else {
            return Ok(None);
        };
        let url = item["url"].as_str().unwrap_or("").trim();
        if url.is_empty() {
            return Ok(None);
        }
        let url = https(url);
        let trial = !item["freeTrialInfo"].is_null();
        Ok(Some(TrackUrl { url, trial }))
    }

    /// 获取网易云原生同步歌词与中文翻译
    pub fn lyric(&self, db: i64) -> Result<Option<NeteaseLyric>, String> {
        let agent = make_agent(12);
        let body = json!({ "id": db, "lv": -1, "tv": -1, "rv": -1, "yv": -1 });
        let value = post_eapi(&agent, self, "/api/song/lyric", body)?;
        if value["nolyric"].as_bool() == Some(true) || value["pureMusic"].as_bool() == Some(true) {
            return Ok(Some(NeteaseLyric { main: String::new(), trans: None }));
        }
        let Some(main) = value["lrc"]["lyric"].as_str().map(str::to_string) else {
            return Ok(None);
        };
        let trans = value["tlyric"]["lyric"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok(Some(NeteaseLyric { main, trans }))
    }
}

fn session_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("tuns").join("session.json"))
}

/// 常驻的网易云后台连接
pub struct Netease {
    pub session: Session,
    commands: Sender<Command>,
    pub events: Receiver<Event>,
}

impl Netease {
    pub fn start() -> Self {
        let session = Session::load();
        let (tx_cmd, rx_cmd) = channel();
        let (tx_evt, rx_evt) = channel();
        let bg_session = session.clone();
        thread::spawn(move || worker(bg_session, rx_cmd, tx_evt));
        Self { session, commands: tx_cmd, events: rx_evt }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.commands.send(cmd);
    }
}

fn worker(session: Session, commands: Receiver<Command>, events: Sender<Event>) {
    let agent = make_agent(15);
    let mut liked: HashSet<i64> = HashSet::new();
    let mut loaded_playlists: HashSet<String> = HashSet::new();
    let mut pending_playlists: Vec<String> = Vec::new();
    let mut liked_playlist_id: Option<String> = None;
    let mut active_playlist: Option<String> = None;
    let mut qr_key: Option<String> = None;
    let mut qr_next_poll = Instant::now();
    let mut next_auto_sync = Instant::now() + AUTO_SYNC_INTERVAL;

    let send = |evt: Event| {
        let _ = events.send(evt);
    };

    let queue_initial = |playlists: &[Playlist], active: Option<&str>, pending: &mut Vec<String>, liked_pl: &mut Option<String>| {
        *liked_pl = playlists.iter().find(|p| p.id != DAILY_ID).map(|p| p.id.clone());
        pending.clear();
        // 优先加载当前正在看的歌单，再预加载每日推荐和前几个歌单
        if let Some(id) = active
            && playlists.iter().any(|p| p.id == id)
        {
            pending.push(id.to_string());
        }
        for p in playlists.iter().take(5) {
            if !pending.contains(&p.id) {
                pending.push(p.id.clone());
            }
        }
    };

    // 启动时如果已有持久化会话，先校验登录态并拉歌单；否则直接生成登录二维码
    if session.has_login() {
        match load_account_and_playlists(&agent, &session, &mut liked) {
            Ok(Some((nickname, playlists))) => {
                send(Event::LoggedIn { nickname });
                queue_initial(&playlists, None, &mut pending_playlists, &mut liked_playlist_id);
                active_playlist = playlists.first().map(|p| p.id.clone());
                send(Event::Playlists(playlists));
            }
            Ok(None) => {
                session.clear();
                start_qr(&agent, &session, &mut qr_key, &mut qr_next_poll, &send);
            }
            Err(err) => {
                send(Event::Error(format!("无法连接网易云：{err}")));
            }
        }
    } else {
        start_qr(&agent, &session, &mut qr_key, &mut qr_next_poll, &send);
    }

    loop {
        let timeout = if qr_key.is_some() {
            Duration::from_millis(200)
        } else if !pending_playlists.is_empty() {
            Duration::from_millis(120)
        } else {
            Duration::from_secs(2)
        };

        match commands.recv_timeout(timeout) {
            Ok(Command::StartQr) => {
                pending_playlists.clear();
                start_qr(&agent, &session, &mut qr_key, &mut qr_next_poll, &send);
            }
            Ok(Command::Logout) => {
                session.clear();
                liked.clear();
                loaded_playlists.clear();
                pending_playlists.clear();
                liked_playlist_id = None;
                active_playlist = None;
                send(Event::LoggedOut);
                start_qr(&agent, &session, &mut qr_key, &mut qr_next_poll, &send);
            }
            Ok(Command::Refresh { active, silent }) => {
                if let Some(id) = active {
                    active_playlist = Some(id);
                }
                loaded_playlists.clear();
                next_auto_sync = Instant::now() + AUTO_SYNC_INTERVAL;
                match load_account_and_playlists(&agent, &session, &mut liked) {
                    Ok(Some((nickname, playlists))) => {
                        send(Event::LoggedIn { nickname });
                        queue_initial(&playlists, active_playlist.as_deref(), &mut pending_playlists, &mut liked_playlist_id);
                        send(Event::Playlists(playlists));
                        if !silent {
                            send(Event::Notice("歌单已刷新".into()));
                        }
                    }
                    Ok(None) => {
                        session.clear();
                        send(Event::LoggedOut);
                        start_qr(&agent, &session, &mut qr_key, &mut qr_next_poll, &send);
                    }
                    Err(err) => {
                        if !silent {
                            send(Event::Notice(format!("刷新失败：{err}")));
                        }
                    }
                }
            }
            Ok(Command::RefreshPlaylist(id)) => {
                active_playlist = Some(id.clone());
                pending_playlists.retain(|p| p != &id);
                match fetch_any_playlist(&agent, &session, &id, &liked) {
                    Ok(songs) => {
                        loaded_playlists.insert(id.clone());
                        send(Event::Songs { playlist: id, songs });
                        send(Event::Notice("当前歌单已刷新".into()));
                    }
                    Err(err) => send(Event::Notice(format!("刷新歌单失败：{err}"))),
                }
            }
            Ok(Command::LoadPlaylist(id)) => {
                active_playlist = Some(id.clone());
                if loaded_playlists.contains(&id) {
                    continue;
                }
                pending_playlists.retain(|p| p != &id);
                match fetch_any_playlist(&agent, &session, &id, &liked) {
                    Ok(songs) => {
                        loaded_playlists.insert(id.clone());
                        send(Event::Songs { playlist: id, songs });
                    }
                    Err(err) => send(Event::Notice(format!("读取歌单失败：{err}"))),
                }
            }
            Ok(Command::Like { db, liked: yes }) => {
                if yes { liked.insert(db); } else { liked.remove(&db); }
                let _ = post_eapi(&agent, &session, "/api/radio/like", json!({ "trackId": db, "like": yes }));
                // 同步刷新“我喜欢的音乐”歌单，不必重启就能看到刚收藏的歌
                if let Some(fav_id) = liked_playlist_id.clone() {
                    thread::sleep(Duration::from_millis(250));
                    if let Ok(songs) = fetch_any_playlist(&agent, &session, &fav_id, &liked) {
                        loaded_playlists.insert(fav_id.clone());
                        send(Event::Songs { playlist: fav_id, songs });
                    }
                }
            }
            Ok(Command::Search(query)) => {
                match cloud_search(&agent, &session, &query, &liked) {
                    Ok(songs) => send(Event::SearchResults { query, songs }),
                    Err(err) => {
                        send(Event::SearchResults { query, songs: Vec::new() });
                        send(Event::Notice(format!("搜歌失败：{err}")));
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }

        // 轮询二维码扫码状态
        if let Some(key) = qr_key.clone()
            && Instant::now() >= qr_next_poll
        {
            qr_next_poll = Instant::now() + Duration::from_millis(1600);
            match poll_qr(&agent, &session, &key) {
                Ok(QrState::Waiting) => {}
                Ok(QrState::Scanned(nickname)) => send(Event::QrScanned { nickname }),
                Ok(QrState::Expired) => start_qr(&agent, &session, &mut qr_key, &mut qr_next_poll, &send),
                Ok(QrState::Success) => {
                    qr_key = None;
                    session.save();
                    match load_account_and_playlists(&agent, &session, &mut liked) {
                        Ok(Some((nickname, playlists))) => {
                            session.save();
                            send(Event::LoggedIn { nickname });
                            queue_initial(&playlists, None, &mut pending_playlists, &mut liked_playlist_id);
                            active_playlist = playlists.first().map(|p| p.id.clone());
                            next_auto_sync = Instant::now() + AUTO_SYNC_INTERVAL;
                            send(Event::Playlists(playlists));
                        }
                        Ok(None) => send(Event::Error("登录状态验证失败，请重新扫码".into())),
                        Err(err) => send(Event::Error(format!("拉取歌单失败：{err}"))),
                    }
                }
                Err(err) => send(Event::Error(format!("检查扫码状态失败：{err}"))),
            }
        }

        // 后台轻柔加载待刷新歌单
        if qr_key.is_none()
            && let Some(id) = pending_playlists.first().cloned()
        {
            pending_playlists.remove(0);
            if !loaded_playlists.contains(&id)
                && let Ok(songs) = fetch_any_playlist(&agent, &session, &id, &liked)
            {
                loaded_playlists.insert(id.clone());
                send(Event::Songs { playlist: id, songs });
            }
        }

        // 定时后台静默同步：在手机/网页端加歌后，无需重启即可自动出现
        if qr_key.is_none() && pending_playlists.is_empty() && session.has_login() && Instant::now() >= next_auto_sync {
            next_auto_sync = Instant::now() + AUTO_SYNC_INTERVAL;
            if let Ok(Some((_, playlists))) = load_account_and_playlists(&agent, &session, &mut liked) {
                send(Event::Playlists(playlists));
                // 只静默刷新当前正在看的歌单和“我喜欢的音乐”，控制请求频率
                let mut targets = Vec::new();
                if let Some(id) = active_playlist.clone() {
                    targets.push(id);
                }
                if let Some(fav) = liked_playlist_id.clone()
                    && !targets.contains(&fav)
                {
                    targets.push(fav);
                }
                for id in targets {
                    if let Ok(songs) = fetch_any_playlist(&agent, &session, &id, &liked) {
                        loaded_playlists.insert(id.clone());
                        send(Event::Songs { playlist: id, songs });
                    }
                }
            }
        }
    }
}

fn fetch_any_playlist(agent: &ureq::Agent, session: &Session, id: &str, liked: &HashSet<i64>) -> Result<Vec<Song>, String> {
    if id == DAILY_ID {
        fetch_daily_songs(agent, session, liked)
    } else {
        fetch_playlist_songs(agent, session, id, liked)
    }
}

fn start_qr(
    agent: &ureq::Agent,
    session: &Session,
    qr_key: &mut Option<String>,
    next_poll: &mut Instant,
    send: &impl Fn(Event),
) {
    match fetch_qr_key(agent, session) {
        Ok(key) => {
            let url = format!("https://music.163.com/login?codekey={key}");
            if let Some(matrix) = QrMatrix::from_url(&url) {
                *qr_key = Some(key);
                *next_poll = Instant::now() + Duration::from_millis(1800);
                send(Event::QrReady(matrix));
            } else {
                send(Event::Error("生成登录二维码失败".into()));
            }
        }
        Err(err) => {
            *qr_key = None;
            send(Event::Error(format!("无法获取网易云登录二维码：{err}")));
        }
    }
}

enum QrState {
    Expired,
    Waiting,
    Scanned(String),
    Success,
}

fn fetch_qr_key(agent: &ureq::Agent, session: &Session) -> Result<String, String> {
    let value = post_eapi(agent, session, "/api/login/qrcode/unikey", json!({ "type": 1 }))?;
    value["unikey"].as_str().map(str::to_string).ok_or_else(|| "服务器没有返回 unikey".into())
}

fn poll_qr(agent: &ureq::Agent, session: &Session, key: &str) -> Result<QrState, String> {
    let value = post_eapi(agent, session, "/api/login/qrcode/client/login", json!({ "key": key, "type": 1 }))?;
    let code = value["code"].as_i64().unwrap_or(0);
    match code {
        800 => Ok(QrState::Expired),
        801 => Ok(QrState::Waiting),
        802 => Ok(QrState::Scanned(value["nickname"].as_str().unwrap_or("").into())),
        803 => Ok(QrState::Success),
        other => Err(format!("未知状态码 {other}")),
    }
}

fn load_account_and_playlists(
    agent: &ureq::Agent,
    session: &Session,
    liked: &mut HashSet<i64>,
) -> Result<Option<(String, Vec<Playlist>)>, String> {
    let account = post_eapi(agent, session, "/api/nuser/account/get", json!({}))?;
    let Some(profile) = account["profile"].as_object() else {
        return Ok(None);
    };
    let Some(uid) = profile.get("userId").and_then(Value::as_i64) else {
        return Ok(None);
    };
    let nickname = profile.get("nickname").and_then(Value::as_str).unwrap_or("网易云用户").to_string();
    {
        let mut jar = session.inner.lock().unwrap();
        jar.uid = Some(uid);
        jar.nickname = Some(nickname.clone());
    }
    session.save();

    if let Ok(like_res) = post_eapi(agent, session, "/api/song/like/get", json!({ "uid": uid }))
        && let Some(ids) = like_res["ids"].as_array()
    {
        liked.clear();
        for id in ids.iter().filter_map(Value::as_i64) {
            liked.insert(id);
        }
    }

    let list_res = post_eapi(agent, session, "/api/user/playlist", json!({ "uid": uid, "limit": 100, "offset": 0, "includeVideo": true }))?;
    let mut playlists = vec![Playlist::empty(DAILY_ID.into(), "每日推荐".into())];
    playlists.extend(parse_playlists(&list_res));
    Ok(Some((nickname, playlists)))
}

fn fetch_daily_songs(agent: &ureq::Agent, session: &Session, liked: &HashSet<i64>) -> Result<Vec<Song>, String> {
    let value = post_eapi(agent, session, "/api/v3/discovery/recommend/songs", json!({}))?;
    let songs = value["data"]["dailySongs"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|item| parse_song(item, liked)).collect())
        .unwrap_or_default();
    Ok(songs)
}

fn fetch_playlist_songs(agent: &ureq::Agent, session: &Session, id: &str, liked: &HashSet<i64>) -> Result<Vec<Song>, String> {
    let pid: i64 = id.parse().map_err(|_| "歌单编号无效".to_string())?;
    let detail = post_eapi(agent, session, "/api/v6/playlist/detail", json!({ "id": pid, "n": 1000, "s": 0 }))?;
    let playlist = &detail["playlist"];

    let mut by_id: HashMap<i64, Song> = HashMap::new();
    if let Some(tracks) = playlist["tracks"].as_array() {
        for item in tracks {
            if let Some(song) = parse_song(item, liked) {
                by_id.insert(song.db, song);
            }
        }
    }

    let ordered_ids: Vec<i64> = playlist["trackIds"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|t| t["id"].as_i64()).collect())
        .unwrap_or_default();

    let missing: Vec<i64> = ordered_ids.iter().copied().filter(|id| !by_id.contains_key(id)).collect();
    // 最多分批拉取前 1000 首，避免超大歌单触发风控
    for chunk in missing.chunks(200).take(5) {
        let c = serde_json::to_string(&chunk.iter().map(|&id| json!({ "id": id })).collect::<Vec<_>>()).unwrap_or_default();
        if let Ok(res) = post_eapi(agent, session, "/api/v3/song/detail", json!({ "c": c }))
            && let Some(songs) = res["songs"].as_array()
        {
            for item in songs {
                if let Some(song) = parse_song(item, liked) {
                    by_id.insert(song.db, song);
                }
            }
        }
        thread::sleep(Duration::from_millis(120));
    }

    if ordered_ids.is_empty() {
        return Ok(by_id.into_values().collect());
    }
    Ok(ordered_ids.into_iter().filter_map(|id| by_id.remove(&id)).collect())
}

fn cloud_search(agent: &ureq::Agent, session: &Session, query: &str, liked: &HashSet<i64>) -> Result<Vec<Song>, String> {
    let res = post_eapi(
        agent,
        session,
        "/api/cloudsearch/pc",
        json!({ "s": query, "type": 1, "limit": 30, "offset": 0, "total": true }),
    )?;
    let songs = res["result"]["songs"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|item| parse_song(item, liked)).collect())
        .unwrap_or_default();
    Ok(songs)
}

fn parse_playlists(value: &Value) -> Vec<Playlist> {
    value["playlist"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item["id"].as_i64()?.to_string();
                    let name = item["name"].as_str()?.to_string();
                    Some(Playlist::empty(id, name))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_song(item: &Value, liked: &HashSet<i64>) -> Option<Song> {
    let db = item["id"].as_i64()?;
    let title = item["name"].as_str()?.trim().to_string();
    if title.is_empty() {
        return None;
    }
    let artists = item["ar"]
        .as_array()
        .or_else(|| item["artists"].as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a["name"].as_str())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .unwrap_or_default();
    let album_obj = if item["al"].is_object() { &item["al"] } else { &item["album"] };
    let album = album_obj["name"].as_str().unwrap_or("").to_string();
    let cover_url = album_obj["picUrl"].as_str().filter(|s| !s.is_empty()).map(https);
    let ms = item["dt"].as_u64().or_else(|| item["duration"].as_u64()).unwrap_or(0);
    let seconds = (ms / 1000) as u32;
    Some(Song { db, title, artist: artists, album, seconds, liked: liked.contains(&db), cover_url, local_path: None })
}

fn https(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        url.to_string()
    }
}

fn make_agent(secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(secs))).build().into()
}

/// 发送一次 eapi 加密请求，自动携带与保存 Cookie
fn post_eapi(agent: &ureq::Agent, session: &Session, api_path: &str, mut body: Value) -> Result<Value, String> {
    let (cookie_header, header_json) = {
        let jar = session.inner.lock().unwrap();
        let req_id = format!("{}", SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis()) % 100_000_000);
        let h = json!({
            "os": "pc",
            "appver": "3.0.18.203152",
            "deviceId": jar.device_id,
            "requestId": req_id,
            "osver": "Microsoft-Windows-10-Professional-build-22631-64bit",
            "channel": "netease",
            "MUSIC_U": jar.cookies.get("MUSIC_U").cloned().unwrap_or_default(),
            "__csrf": jar.cookies.get("__csrf").cloned().unwrap_or_default(),
        });
        (jar.cookie_header(), h.to_string())
    };

    let obj = body.as_object_mut().ok_or_else(|| "请求体必须是对象".to_string())?;
    obj.insert("header".into(), Value::String(header_json));
    obj.insert("e_r".into(), Value::Bool(false));

    let json_text = serde_json::to_string(&Value::Object(Map::from_iter(obj.clone()))).map_err(|e| e.to_string())?;
    let encrypted = eapi_encrypt(api_path, &json_text);
    let suffix = api_path.strip_prefix("/api/").unwrap_or(api_path.trim_start_matches('/'));
    let url = format!("{EAPI_HOST}/eapi/{suffix}");

    let mut response = agent
        .post(&url)
        .header("User-Agent", USER_AGENT)
        .header("Referer", "https://music.163.com")
        .header("Cookie", &cookie_header)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(format!("params={encrypted}"))
        .map_err(|e| e.to_string())?;

    let set_cookies: Vec<String> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    if !set_cookies.is_empty() {
        session.inner.lock().unwrap().apply_set_cookies(&set_cookies);
    }

    let bytes = response.body_mut().with_config().limit(20 * 1024 * 1024).read_to_vec().map_err(|e| e.to_string())?;
    let plain = if bytes.first().is_some_and(|&b| b == b'{' || b == b'[') {
        bytes
    } else {
        eapi_decrypt(&bytes).ok_or_else(|| "无法解密网易云返回数据".to_string())?
    };
    serde_json::from_slice(&plain).map_err(|e| format!("返回 JSON 解析失败：{e}"))
}

/// eapi 请求加密：MD5 摘要 + AES-128-ECB（PKCS7）+ 大写十六进制
pub fn eapi_encrypt(api_path: &str, json_text: &str) -> String {
    let message = format!("nobody{api_path}use{json_text}md5forencrypt");
    let digest = format!("{:x}", md5::compute(message.as_bytes()));
    let text = format!("{api_path}-36cd479b6b5-{json_text}-36cd479b6b5-{digest}");
    let encrypted = aes_ecb_encrypt(text.as_bytes(), EAPI_KEY);
    let mut hex = String::with_capacity(encrypted.len() * 2);
    for b in encrypted {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02X}");
    }
    hex
}

fn aes_ecb_encrypt(data: &[u8], key: &[u8; 16]) -> Vec<u8> {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let pad = 16 - (data.len() % 16);
    let mut out = Vec::with_capacity(data.len() + pad);
    out.extend_from_slice(data);
    out.resize(data.len() + pad, pad as u8);
    for chunk in out.chunks_exact_mut(16) {
        cipher.encrypt_block(GenericArray::from_mut_slice(chunk));
    }
    out
}

pub fn eapi_decrypt(data: &[u8]) -> Option<Vec<u8>> {
    if data.is_empty() || !data.len().is_multiple_of(16) {
        return None;
    }
    let cipher = Aes128::new(GenericArray::from_slice(EAPI_KEY));
    let mut out = data.to_vec();
    for chunk in out.chunks_exact_mut(16) {
        cipher.decrypt_block(GenericArray::from_mut_slice(chunk));
    }
    let pad = *out.last()? as usize;
    if pad == 0 || pad > 16 || pad > out.len() {
        return None;
    }
    if !out[out.len() - pad..].iter().all(|&b| b as usize == pad) {
        return None;
    }
    out.truncate(out.len() - pad);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eapi_encrypt_and_decrypt_round_trip() {
        let hex = eapi_encrypt("/api/login/qrcode/unikey", r#"{"type":1}"#);
        assert!(hex.len().is_multiple_of(32));
        let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        let plain = String::from_utf8(eapi_decrypt(&bytes).unwrap()).unwrap();
        assert!(plain.starts_with("/api/login/qrcode/unikey-36cd479b6b5-{\"type\":1}-36cd479b6b5-"));
    }

    #[test]
    fn parses_netease_song_and_playlists() {
        let liked: HashSet<i64> = [347230].into_iter().collect();
        let raw = json!({
            "id": 347230,
            "name": "海阔天空",
            "ar": [{ "name": "Beyond" }],
            "al": { "name": "乐与怒", "picUrl": "http://p1.music.126.net/test.jpg" },
            "dt": 326000
        });
        let song = parse_song(&raw, &liked).unwrap();
        assert_eq!(song.db, 347230);
        assert_eq!(song.title, "海阔天空");
        assert_eq!(song.artist, "Beyond");
        assert_eq!(song.album, "乐与怒");
        assert_eq!(song.seconds, 326);
        assert!(song.liked);
        assert_eq!(song.cover_url.as_deref(), Some("https://p1.music.126.net/test.jpg"));

        let pl = parse_playlists(&json!({ "playlist": [{ "id": 12345, "name": "我喜欢的音乐" }] }));
        assert_eq!(pl.len(), 1);
        assert_eq!((pl[0].id.as_str(), pl[0].name.as_str()), ("12345", "我喜欢的音乐"));
    }

    #[test]
    fn qr_matrix_builds_for_login_url() {
        let qr = QrMatrix::from_url("https://music.163.com/login?codekey=test-unikey-123456").unwrap();
        assert!(qr.width >= 21);
        assert_eq!(qr.cells.len(), qr.width * qr.width);
    }

    /// 联网验证真实网易云 eapi 接口（平时跳过：`cargo test -- --ignored`）
    #[test]
    #[ignore]
    fn live_netease_qr_key_and_lyric() {
        let session = Session::load();
        let agent = make_agent(12);
        let key = fetch_qr_key(&agent, &session).expect("应能拿到 unikey");
        assert!(!key.is_empty());
        let lyric = session.lyric(347230).expect("应能拿到歌词").unwrap();
        assert!(lyric.main.contains('['));
    }
}
