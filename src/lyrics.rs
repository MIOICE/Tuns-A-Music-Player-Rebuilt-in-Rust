//! 歌词：优先读取网易云原生同步歌词并缓存，找不到时回退到公开歌词库 LRCLIB。

use crate::{library::Song, netease::{NeteaseLyric, Session}};
use serde_json::{Value, json};
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::mpsc::{Receiver, Sender, channel},
    thread,
    time::Duration,
};

const SERVER: &str = "https://lrclib.net/api";

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// 从第几秒开始唱
    pub at: f32,
    pub text: String,
    /// 可选中文翻译（网易云 tlyric 按时间戳对齐）
    pub trans: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Lyrics {
    Off,
    Loading,
    /// 每句都有时间，可以跟着唱
    Synced(Vec<Line>),
    /// 只有文字
    Plain(Vec<String>),
    Instrumental,
    Missing,
    Failed,
}

impl Lyrics {
    /// 没有歌词可显示时的说明
    pub fn notice(&self) -> Option<&'static str> {
        match self {
            Lyrics::Loading => Some("正在找歌词…"),
            Lyrics::Instrumental => Some("纯音乐，请欣赏"),
            Lyrics::Missing => Some("没有找到这首歌的歌词"),
            Lyrics::Failed => Some("暂时连不上歌词库"),
            Lyrics::Off | Lyrics::Synced(_) | Lyrics::Plain(_) => None,
        }
    }

    pub fn lines(&self) -> Vec<&str> {
        match self {
            Lyrics::Synced(lines) => lines.iter().map(|line| line.text.as_str()).collect(),
            Lyrics::Plain(lines) => lines.iter().map(String::as_str).collect(),
            _ => Vec::new(),
        }
    }

    /// 返回（原文, 可选翻译）对，供磨砂风双语歌词排版使用
    pub fn paired_lines(&self, show_trans: bool) -> Vec<(&str, Option<&str>)> {
        match self {
            Lyrics::Synced(lines) => lines
                .iter()
                .map(|line| (line.text.as_str(), if show_trans { line.trans.as_deref() } else { None }))
                .collect(),
            Lyrics::Plain(lines) => lines.iter().map(|s| (s.as_str(), None)).collect(),
            _ => Vec::new(),
        }
    }

    /// 此刻唱到第几句（可以有小数）。没有时间的歌词按播放进度大致滚动
    pub fn place(&self, position: f32, progress: f32) -> f32 {
        match self {
            // 提前一点点切换，眼睛才跟得上
            Lyrics::Synced(lines) => lines.partition_point(|line| line.at <= position + 0.25).saturating_sub(1) as f32,
            Lyrics::Plain(lines) => progress * lines.len().saturating_sub(1) as f32,
            _ => 0.0,
        }
    }
}

pub struct Book {
    pub enabled: bool,
    /// 磨砂风里是否一并显示翻译歌词
    pub translation: bool,
    pub lyrics: Lyrics,
    /// 正在显示哪首歌的歌词
    song: Option<Key>,
    /// None = 演示模式，不联网
    remote: Option<(Sender<Key>, Receiver<Answer>)>,
}

type Answer = (Key, Lyrics);

/// 查询歌词需要的全部信息
#[derive(Clone, PartialEq, Hash)]
struct Key {
    db: i64,
    title: String,
    artist: String,
    album: String,
    seconds: u32,
    local_path: Option<PathBuf>,
}

impl Book {
    pub fn new(session: Option<Session>) -> Self {
        let remote = session.map(|session| {
            let (ask, asked) = channel::<Key>();
            let (tell, told) = channel();
            thread::spawn(move || {
                while let Ok(mut key) = asked.recv() {
                    // 连续切歌时稍等一下，只查最后停下的那首
                    while let Ok(newer) = asked.recv_timeout(Duration::from_millis(300)) {
                        key = newer;
                    }
                    let lyrics = find(&session, &key);
                    if tell.send((key, lyrics)).is_err() {
                        return;
                    }
                }
            });
            (ask, told)
        });
        Self { enabled: false, translation: true, lyrics: Lyrics::Off, song: None, remote }
    }

    pub fn tick(&mut self, song: Option<&Song>) {
        if !self.enabled {
            (self.lyrics, self.song) = (Lyrics::Off, None);
            return;
        }
        let key = song.map(|s| Key {
            db: s.db,
            title: s.title.clone(),
            artist: s.artist.clone(),
            album: s.album.clone(),
            seconds: s.seconds,
            local_path: s.local_path.clone(),
        });
        if key != self.song {
            self.song = key.clone();
            self.lyrics = match (&self.remote, key) {
                (_, None) => Lyrics::Off,
                (None, Some(key)) => made_up(key.seconds),
                (Some((ask, _)), Some(key)) => {
                    let _ = ask.send(key);
                    Lyrics::Loading
                }
            };
        }
        if let Some((_, told)) = &self.remote {
            for (key, lyrics) in told.try_iter() {
                if self.song.as_ref() == Some(&key) {
                    self.lyrics = lyrics; // 晚到的旧结果直接丢掉
                }
            }
        }
    }
}

/// 演示用的假歌词
fn made_up(seconds: u32) -> Lyrics {
    let lines = ["湖面还没有醒来", "灯塔先眨了眨眼", "有一只小船经过", "把月光推向岸边", "", "风翻过芦苇的时候", "我听见远处的山", "正慢慢地、慢慢地唱歌"];
    let count = seconds / 6;
    Lyrics::Synced((0..count).map(|i| Line { at: i as f32 * 6.0, text: lines[i as usize % lines.len()].into(), trans: None }).collect())
}

fn find(session: &Session, key: &Key) -> Lyrics {
    // 0. 本地曲目优先读同目录同名 .lrc 歌词
    if let Some(path) = &key.local_path
        && let Some(lrc) = crate::local::read_sidecar_lrc(path)
    {
        let parsed = parse_ncm(&lrc, None);
        if !matches!(parsed, Lyrics::Missing) {
            return parsed;
        }
    }

    // 1. 优先读网易云双语歌词缓存或直接查网易云
    if key.db > 0 {
        let ncm_cache = ncm_cache_path(key.db);
        if let Some(saved) = ncm_cache.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            return parse_ncm_cached(&saved);
        }
        if let Ok(Some(NeteaseLyric { main, trans })) = session.lyric(key.db) {
            let parsed = if main.is_empty() { Lyrics::Instrumental } else { parse_ncm(&main, trans.as_deref()) };
            if !matches!(parsed, Lyrics::Missing)
                && let Some(path) = ncm_cache
            {
                let _ = path.parent().map(std::fs::create_dir_all);
                let data = json!({ "instrumental": main.is_empty(), "main": main, "trans": trans });
                let _ = std::fs::write(path, data.to_string());
            }
            if !matches!(parsed, Lyrics::Missing) {
                return parsed;
            }
        }
    }

    // 2. 网易云没查到时，回退到 LRCLIB
    let path = cache_path(key);
    if let Some(saved) = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()) {
        return read(&saved);
    }
    match ask(key) {
        Ok(Some(found)) => {
            if let Some(path) = path {
                let _ = path.parent().map(std::fs::create_dir_all);
                let _ = std::fs::write(path, found.to_string());
            }
            read(&found)
        }
        Ok(None) => Lyrics::Missing,
        Err(()) => Lyrics::Failed,
    }
}

fn parse_ncm_cached(value: &Value) -> Lyrics {
    if value["instrumental"].as_bool() == Some(true) {
        return Lyrics::Instrumental;
    }
    let main = value["main"].as_str().unwrap_or("");
    let trans = value["trans"].as_str();
    parse_ncm(main, trans)
}

fn parse_ncm(main: &str, trans: Option<&str>) -> Lyrics {
    let mut timed = parse(main);
    if !timed.is_empty() {
        if let Some(t) = trans {
            merge_translation(&mut timed, t);
        }
        return Lyrics::Synced(timed);
    }
    let plain: Vec<String> = main.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    if !plain.is_empty() { Lyrics::Plain(plain) } else { Lyrics::Missing }
}

/// 按时间戳（±0.5 秒内最近一句）把网易云中文翻译配对到原文行
fn merge_translation(lines: &mut [Line], trans_lrc: &str) {
    let trans_lines = parse(trans_lrc);
    for t in trans_lines {
        let text = t.text.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(target) = lines
            .iter_mut()
            .filter(|l| !l.text.trim().is_empty() && (l.at - t.at).abs() <= 0.5)
            .min_by(|a, b| (a.at - t.at).abs().total_cmp(&(b.at - t.at).abs()))
            && target.text.trim() != text
        {
            target.trans = Some(text.to_string());
        }
    }
}

fn ncm_cache_path(db: i64) -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("tuns").join("cache").join("lyrics").join(format!("ncm_{db}.json")))
}

/// 先按完整信息精确查找，再放宽到歌名加歌手
fn ask(key: &Key) -> Result<Option<Value>, ()> {
    let exact = [
        ("track_name", key.title.as_str()),
        ("artist_name", &key.artist),
        ("album_name", &key.album),
        ("duration", &key.seconds.to_string()),
    ];
    // 精确查找要求信息齐全，缺了服务器会报错
    let complete = !key.album.is_empty() && key.seconds > 0;
    if complete
        && let Some(found) = get("get", &exact)?
        && read(&found) != Lyrics::Missing
    {
        return Ok(Some(found));
    }
    let title = plain_title(&key.title);
    let found = get("search", &[("track_name", title), ("artist_name", &key.artist)])?;
    Ok(found.and_then(|list| best(list.as_array()?, key.seconds)))
}

fn get(path: &str, query: &[(&str, &str)]) -> Result<Option<Value>, ()> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(12))).build().into();
    let request = agent.get(format!("{SERVER}/{path}")).header("User-Agent", "tuns/0.1").query_pairs(query.iter().copied());
    match request.call() {
        Ok(mut response) => {
            let text = response.body_mut().read_to_string().map_err(|_| ())?;
            serde_json::from_str(&text).map(Some).map_err(|_| ())
        },
        // 404 是没有这首歌，400 是信息不合要求，都算没找到
        Err(ureq::Error::StatusCode(400 | 404)) => Ok(None),
        Err(_) => Err(()),
    }
}

/// 去掉 “(feat. …)”“- Remastered” 之类的附注，更容易查到
fn plain_title(title: &str) -> &str {
    let lower = title.to_ascii_lowercase();
    let cut = ["(feat", "[feat", "(with ", " - remaster", "(remaster"].iter().filter_map(|mark| lower.find(mark)).min();
    let short = title[..cut.unwrap_or(title.len())].trim();
    if short.is_empty() { title } else { short }
}

/// 时长必须接近，否则多半是另一个版本；同样接近时优先带时间的
fn best(list: &[Value], seconds: u32) -> Option<Value> {
    let gap = |item: &Value| (item["duration"].as_f64().unwrap_or(-99.0) - seconds as f64).abs();
    let rank = |item: &Value| (!matches!(read(item), Lyrics::Synced(_)), (gap(item) * 10.0) as i64);
    list.iter().filter(|item| gap(item) <= 4.0 && read(item) != Lyrics::Missing).min_by_key(|item| rank(item)).cloned()
}

fn read(item: &Value) -> Lyrics {
    if let Some(text) = item["syncedLyrics"].as_str() {
        let lines = parse(text);
        if !lines.is_empty() {
            return Lyrics::Synced(lines);
        }
    }
    if let Some(text) = item["plainLyrics"].as_str().filter(|text| !text.trim().is_empty()) {
        return Lyrics::Plain(text.lines().map(|line| line.trim().to_string()).collect());
    }
    if item["instrumental"].as_bool() == Some(true) { Lyrics::Instrumental } else { Lyrics::Missing }
}

/// 解析 LRC 格式：`[01:23.45]歌词`，一行可以有多个时间
fn parse(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut rest = line.trim();
        let mut times = Vec::new();
        while let Some((stamp, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            let time = stamp.split_once(':').and_then(|(m, s)| Some(m.parse::<f32>().ok()? * 60.0 + s.parse::<f32>().ok()?));
            let Some(time) = time else { break };
            times.push(time);
            rest = after.trim_start();
        }
        lines.extend(times.into_iter().map(|at| Line { at, text: rest.to_string(), trans: None }));
    }
    lines.sort_by(|a, b| a.at.total_cmp(&b.at));
    lines
}

fn cache_path(key: &Key) -> Option<PathBuf> {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    Some(dirs::cache_dir()?.join("tuns").join("cache").join("lyrics").join(format!("{:016x}.json", hasher.finish())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_timed_lyrics() {
        let lines = parse("[ar:某人]\n[00:12.50]第二句\n[00:01.00][01:05.25] 第一句\n没有时间的行\n[00:20.00]");
        let expected = [(1.0, "第一句"), (12.5, "第二句"), (20.0, ""), (65.25, "第一句")];
        assert_eq!(lines, expected.map(|(at, text)| Line { at, text: text.into(), trans: None }));
        let lyrics = Lyrics::Synced(lines);
        assert_eq!(lyrics.place(0.0, 0.0), 0.0);
        assert_eq!(lyrics.place(12.3, 0.0), 1.0);
        assert_eq!(lyrics.place(999.0, 1.0), 3.0);
    }

    #[test]
    fn merges_translated_lyrics_by_timestamp() {
        let lyrics = parse_ncm(
            "[00:01.00]Hello world\n[00:05.20]Good night",
            Some("[00:01.05]你好世界\n[00:05.20]晚安"),
        );
        assert_eq!(lyrics.paired_lines(true), vec![("Hello world", Some("你好世界")), ("Good night", Some("晚安"))]);
        assert_eq!(lyrics.paired_lines(false), vec![("Hello world", None), ("Good night", None)]);
    }

    #[test]
    fn picks_the_version_with_matching_length() {
        let list = [
            json!({ "duration": 300.0, "syncedLyrics": "[00:01.00]现场版" }),
            json!({ "duration": 201.0, "plainLyrics": "只有文字" }),
            json!({ "duration": 203.0, "syncedLyrics": "[00:01.00]对的" }),
        ];
        assert_eq!(best(&list, 201).unwrap()["duration"], 203.0);
        assert!(best(&list, 100).is_none());
    }

    #[test]
    fn titles_lose_their_extras() {
        assert_eq!(plain_title("Song (feat. Someone)"), "Song");
        assert_eq!(plain_title("歌名 - Remastered 2011"), "歌名");
        assert_eq!(plain_title("(feat. X)"), "(feat. X)");
        assert_eq!(plain_title("普通歌名"), "普通歌名");
    }

    #[test]
    fn nothing_is_looked_up_while_the_switch_is_off() {
        let library = crate::library::Library::demo();
        let mut book = Book::new(None);
        book.tick(Some(&library.songs[0]));
        assert!(book.lyrics == Lyrics::Off && book.song.is_none());
        book.enabled = true;
        book.tick(Some(&library.songs[0]));
        assert!(matches!(book.lyrics, Lyrics::Synced(_)));
        book.enabled = false;
        book.tick(Some(&library.songs[0]));
        assert_eq!(book.lyrics, Lyrics::Off);
    }

    /// 真的会联网，所以平时跳过：`cargo test -- --ignored`
    #[test]
    #[ignore]
    fn asks_the_real_server() {
        let key = |title: &str, artist: &str| Key { db: 0, title: title.into(), artist: artist.into(), album: String::new(), seconds: 0, local_path: None };
        let found = get("search", &[("track_name", "Twinkle Twinkle Little Star"), ("artist_name", "")]).unwrap().unwrap();
        let seconds = found[0]["duration"].as_f64().unwrap() as u32;
        let artist = found[0]["artistName"].as_str().unwrap().to_string();
        let song = Key { seconds, ..key("Twinkle Twinkle Little Star", &artist) };
        assert!(ask(&song).unwrap().is_some());
        assert_eq!(ask(&key("这首歌肯定不存在 zzqxv", "没有这个人 zzqxv")), Ok(None));
    }
}
