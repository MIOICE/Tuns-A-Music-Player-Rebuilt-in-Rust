//! 播放器知道的一切：歌单、播放状态、封面、歌词，以及网易云连接与音频引擎。

use crate::{
    covers::Covers,
    engine::{Engine, EngineEvent},
    library::Library,
    lyrics::Book,
    netease::{Command as NcmCmd, Event as NcmEvent, Netease, QrMatrix},
    player::{AudioOrder, Player},
    settings::Quality,
};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// 当前音乐来源与网易云连接状态
#[derive(Debug, Clone, PartialEq)]
pub enum Link {
    /// 离线演示数据
    Demo,
    /// 正在校验会话或生成登录二维码
    Connecting,
    /// 展示登录二维码，等待手机网易云扫码
    QrReady(QrMatrix),
    /// 手机已扫码，等待在手机端确认
    QrScanned(String),
    /// 已登录网易云
    Ready { nickname: String },
    /// 连接或登录失败
    Error(String),
}

pub struct World {
    pub library: Library,
    pub player: Player,
    pub covers: Covers,
    pub book: Book,
    pub link: Link,
    pub quality: Quality,
    pub volume: f32,
    pub muted: bool,
    pub close_to_tray: bool,
    /// 顶部轻微提示（如试听片段、暂无版权已跳过、歌单已刷新）及剩余显示秒数
    pub notice: Option<(String, f32)>,
    netease: Option<Netease>,
    engine: Option<Engine>,
    active_ticket: u64,
    prefetched_db: Option<i64>,
    consecutive_skips: usize,
    waveforms: HashMap<i64, Vec<f32>>,
    last_focus_sync: Instant,
}

impl World {
    pub fn demo() -> Self {
        let library = Library::demo();
        let mut player = Player::default();
        player.play(&library, 0, 1);
        Self {
            library,
            player,
            covers: Covers::new(false),
            book: Book::new(None),
            link: Link::Demo,
            quality: Quality::default(),
            volume: 1.0,
            muted: false,
            close_to_tray: false,
            notice: None,
            netease: None,
            engine: None,
            active_ticket: 0,
            prefetched_db: None,
            consecutive_skips: 0,
            waveforms: HashMap::new(),
            last_focus_sync: Instant::now(),
        }
    }

    /// 离线空状态（仅用于单元测试）
    #[cfg(test)]
    pub fn idle() -> Self {
        Self {
            library: Library::default(),
            player: Player::default(),
            covers: Covers::new(false),
            book: Book::new(None),
            link: Link::Connecting,
            quality: Quality::default(),
            volume: 1.0,
            muted: false,
            close_to_tray: false,
            notice: None,
            netease: None,
            engine: None,
            active_ticket: 0,
            prefetched_db: None,
            consecutive_skips: 0,
            waveforms: HashMap::new(),
            last_focus_sync: Instant::now(),
        }
    }

    /// 启动网易云连接与内置音频引擎
    pub fn netease(quality: Quality, volume: f32, muted: bool, close_to_tray: bool) -> Self {
        let netease = Netease::start();
        let session = netease.session.clone();
        let eff_vol = if muted { 0.0 } else { volume.clamp(0.0, 1.0) };
        let engine = Engine::start(session.clone(), eff_vol);
        Self {
            library: Library::default(),
            player: Player::with_audio(),
            covers: Covers::new(true),
            book: Book::new(Some(session)),
            link: Link::Connecting,
            quality,
            volume: volume.clamp(0.0, 1.0),
            muted,
            close_to_tray,
            notice: None,
            netease: Some(netease),
            engine: Some(engine),
            active_ticket: 0,
            prefetched_db: None,
            consecutive_skips: 0,
            waveforms: HashMap::new(),
            last_focus_sync: Instant::now(),
        }
    }

    pub fn is_netease(&self) -> bool {
        self.netease.is_some()
    }

    pub fn effective_volume(&self) -> f32 {
        if self.muted { 0.0 } else { self.volume }
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        if self.volume > 0.0 {
            self.muted = false;
        }
        if let Some(engine) = &self.engine {
            engine.set_volume(self.effective_volume());
        }
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if let Some(engine) = &self.engine {
            engine.set_volume(self.effective_volume());
        }
    }

    pub fn notify(&mut self, text: impl Into<String>, seconds: f32) {
        self.notice = Some((text.into(), seconds));
    }

    /// 打开某个歌单时，如果还没加载详情就按需向网易云拉取
    pub fn ensure_playlist_loaded(&self, index: usize) {
        if let Some(ncm) = &self.netease
            && let Some(list) = self.library.playlists.get(index)
            && !list.loaded
        {
            ncm.send(NcmCmd::LoadPlaylist(list.id.clone()));
        }
    }

    /// 强制刷新某一张歌单
    pub fn refresh_playlist(&mut self, index: usize) {
        if let Some(list) = self.library.playlists.get(index) {
            let id = list.id.clone();
            if let Some(ncm) = &self.netease {
                ncm.send(NcmCmd::RefreshPlaylist(id));
                self.notify("正在刷新当前歌单…", 2.0);
            }
        }
    }

    /// 刷新歌单目录与当前正在看的歌单
    pub fn refresh(&mut self, active_playlist: Option<usize>, silent: bool) {
        let active = active_playlist
            .and_then(|i| self.library.playlists.get(i))
            .map(|p| p.id.clone());
        if let Some(ncm) = &self.netease {
            ncm.send(NcmCmd::Refresh { active, silent });
            if !silent {
                self.notify("正在刷新歌单…", 2.0);
            }
        }
    }

    /// 窗口切回前台时，如果距上次同步已超过 15 秒则静默刷新当前歌单，手机端加歌立即可见
    pub fn on_window_focused(&mut self, active_playlist: Option<usize>) {
        if matches!(self.link, Link::Ready { .. }) && self.last_focus_sync.elapsed() >= Duration::from_secs(15) {
            self.last_focus_sync = Instant::now();
            self.refresh(active_playlist, true);
        }
    }

    pub fn cloud_search(&mut self, query: String) {
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        if let Some(ncm) = &self.netease {
            self.library.begin_cloud_search(trimmed.clone());
            ncm.send(NcmCmd::Search(trimmed));
        }
    }

    pub fn retry_qr(&mut self) {
        if let Some(ncm) = &self.netease {
            self.link = Link::Connecting;
            ncm.send(NcmCmd::StartQr);
        }
    }

    pub fn logout(&mut self) {
        if let Some(engine) = &self.engine {
            engine.stop();
        }
        self.library = Library::default();
        self.player = Player::with_audio();
        self.link = Link::Connecting;
        if let Some(ncm) = &self.netease {
            ncm.send(NcmCmd::Logout);
        }
    }

    pub fn set_quality(&mut self, quality: Quality) {
        self.quality = quality;
        self.prefetched_db = None;
        self.notify(format!("音质已切换为 {}（下首歌生效）", quality.name()), 2.6);
    }

    pub fn tick(&mut self, dt: f32, dragging: bool) {
        if let Some((_, left)) = &mut self.notice {
            *left -= dt;
            if *left <= 0.0 {
                self.notice = None;
            }
        }
        // 拖动时停住，等松手再继续
        if !dragging {
            self.player.tick(&self.library, dt);
        }
        self.covers.receive();
        self.book.tick(self.player.song(&self.library));

        // 1. 接收网易云后台事件
        if let Some(ncm) = &self.netease {
            let incoming: Vec<NcmEvent> = ncm.events.try_iter().collect();
            for event in incoming {
                match event {
                    NcmEvent::QrReady(matrix) => self.link = Link::QrReady(matrix),
                    NcmEvent::QrScanned { nickname } => self.link = Link::QrScanned(nickname),
                    NcmEvent::LoggedIn { nickname } => self.link = Link::Ready { nickname },
                    NcmEvent::LoggedOut => {
                        self.library = Library::default();
                        self.link = Link::Connecting;
                    }
                    NcmEvent::Playlists(playlists) => {
                        self.library.catalogue(playlists);
                    }
                    NcmEvent::Songs { playlist, songs } => {
                        self.library.fill(&playlist, songs);
                    }
                    NcmEvent::SearchResults { query, songs } => {
                        self.library.set_cloud_results(query, songs);
                    }
                    NcmEvent::Error(reason) => self.link = Link::Error(reason),
                    NcmEvent::Notice(msg) => self.notify(msg, 3.0),
                }
            }
        }

        // 2. 把播放器指令转发给内置音频引擎
        self.dispatch_audio_orders();

        // 3. 接收音频引擎事件（进度、播完、无版权跳过、真实波形）
        if let Some(engine) = &self.engine {
            let incoming: Vec<EngineEvent> = engine.events.try_iter().collect();
            for event in incoming {
                match event {
                    EngineEvent::Buffering { ticket } if ticket == self.active_ticket => {
                        self.player.buffering = true;
                    }
                    EngineEvent::Started { ticket, db, duration, trial } if ticket == self.active_ticket => {
                        self.consecutive_skips = 0;
                        self.player.on_started(duration, trial);
                        if let Some(bars) = self.waveforms.get(&db).cloned() {
                            self.player.set_waveform(&self.library, db, bars);
                        }
                        if trial {
                            self.notify("当前为 VIP 试听片段（30 秒）", 3.5);
                        }
                        // 后台静默预取下一首，让顺序切歌几乎零延迟
                        if let Some(next) = self.player.next_db(&self.library)
                            && self.prefetched_db != Some(next)
                        {
                            self.prefetched_db = Some(next);
                            if let Some(engine) = &self.engine {
                                engine.prefetch(next, self.quality);
                            }
                        }
                    }
                    EngineEvent::Progress { ticket, position, playing } if ticket == self.active_ticket => {
                        if !dragging {
                            self.player.on_progress(position, playing);
                        }
                    }
                    EngineEvent::Ended { ticket } if ticket == self.active_ticket => {
                        self.player.on_ended(&self.library);
                    }
                    EngineEvent::Unavailable { ticket, reason } if ticket == self.active_ticket => {
                        self.player.buffering = false;
                        self.consecutive_skips += 1;
                        if self.consecutive_skips < 5 && self.player.upcoming().is_some() {
                            self.notify(format!("{reason}，已自动跳下一首"), 3.0);
                            self.player.next(&self.library);
                        } else {
                            self.player.playing = false;
                            self.notify(reason, 4.0);
                        }
                    }
                    EngineEvent::Waveform { db, bars } => {
                        self.waveforms.insert(db, bars.clone());
                        self.player.set_waveform(&self.library, db, bars);
                    }
                    EngineEvent::Error(msg) => {
                        self.player.buffering = false;
                        self.player.playing = false;
                        self.notify(msg, 4.0);
                    }
                    _ => {}
                }
            }
        }

        // 如果播完或跳过触发了新的播放指令，立刻发给引擎
        self.dispatch_audio_orders();
    }

    fn dispatch_audio_orders(&mut self) {
        if self.engine.is_none() {
            self.player.orders.clear();
            return;
        }
        let orders = std::mem::take(&mut self.player.orders);
        for order in orders {
            match order {
                AudioOrder::Play(db) => {
                    if let Some(engine) = &self.engine {
                        self.active_ticket = engine.play(db, self.quality);
                    }
                    self.prefetched_db = None;
                    if let Some(bars) = self.waveforms.get(&db).cloned() {
                        self.player.set_waveform(&self.library, db, bars);
                    }
                }
                AudioOrder::Pause => {
                    if let Some(engine) = &self.engine {
                        engine.pause();
                    }
                }
                AudioOrder::Resume => {
                    if let Some(engine) = &self.engine {
                        engine.resume();
                    }
                }
                AudioOrder::Seek(sec) => {
                    if let Some(engine) = &self.engine {
                        engine.seek(sec);
                    }
                }
                AudioOrder::Stop => {
                    if let Some(engine) = &self.engine {
                        engine.stop();
                    }
                    self.active_ticket = 0;
                }
            }
        }
    }

    /// 收藏或取消收藏（已登录网易云时会同步写回账号并刷新“我喜欢的音乐”）
    pub fn like(&mut self, song: usize) {
        let liked = !self.library.songs[song].liked;
        let db = self.library.songs[song].db;
        self.library.songs[song].liked = liked;
        self.library.version += 1;
        if let Some(ncm) = &self.netease {
            ncm.send(NcmCmd::Like { db, liked });
        }
    }
}
