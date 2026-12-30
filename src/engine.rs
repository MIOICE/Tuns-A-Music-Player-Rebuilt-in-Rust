//! 内置音频播放引擎（rodio + symphonia）：
//! 负责音频下载缓存（500 MB 上限）、下一首后台预取、精准跳转、
//! 真实进度与播完回报，以及真实 56 段 RMS 波形计算。

use crate::{netease::Session, player::BARS, settings::Quality};
use rodio::{
    Decoder, OutputStream, OutputStreamHandle, Sink, Source,
    cpal::traits::{DeviceTrait, HostTrait},
};
use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

const CACHE_LIMIT_BYTES: u64 = 500 * 1024 * 1024;
const CACHE_TARGET_BYTES: u64 = 420 * 1024 * 1024;
const DEVICE_POLL_INTERVAL: Duration = Duration::from_millis(400);
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";

/// 发给音频引擎的指令
#[derive(Debug)]
pub enum AudioCmd {
    Play { db: i64, quality: Quality, local: Option<PathBuf> },
    Prefetch { db: i64, quality: Quality },
    Pause,
    Resume,
    Seek(f32),
    Volume(f32),
    Stop,
}

/// 音频引擎回报给主界面的状态
#[derive(Debug)]
pub enum EngineEvent {
    Buffering { ticket: u64 },
    Started { ticket: u64, db: i64, duration: Option<f32>, trial: bool },
    Progress { ticket: u64, position: f32, playing: bool },
    Ended { ticket: u64 },
    Unavailable { ticket: u64, reason: String },
    Waveform { db: i64, bars: Vec<f32> },
    OutputChanged(String),
    Error(String),
}

enum InternalCmd {
    User(AudioCmd, u64),
    Loaded { ticket: u64, bytes: Arc<[u8]>, trial: bool },
    Failed { ticket: u64, reason: String },
}

enum LoaderJob {
    Play { ticket: u64, db: i64, quality: Quality, local: Option<PathBuf> },
    Prefetch { db: i64, quality: Quality },
}

pub struct Engine {
    cmd_tx: Sender<InternalCmd>,
    pub events: Receiver<EngineEvent>,
    ticket: Arc<AtomicU64>,
}

impl Engine {
    pub fn start(session: Session, initial_volume: f32) -> Self {
        let (cmd_tx, cmd_rx) = channel::<InternalCmd>();
        let (evt_tx, evt_rx) = channel::<EngineEvent>();
        let (load_tx, load_rx) = channel::<LoaderJob>();
        let (wave_tx, wave_rx) = channel::<(i64, Arc<[u8]>)>();
        let ticket = Arc::new(AtomicU64::new(0));

        // 波形计算线程（不阻塞下载也不阻塞播放）
        let wave_evt = evt_tx.clone();
        thread::spawn(move || waveform_worker(wave_rx, wave_evt));

        // 下载与预取缓存线程
        let load_cmd = cmd_tx.clone();
        let load_ticket = ticket.clone();
        thread::spawn(move || loader_worker(session, load_rx, load_cmd, wave_tx, load_ticket));

        // 音频输出与播放控制线程
        thread::spawn(move || audio_worker(cmd_rx, load_tx, evt_tx, initial_volume.clamp(0.0, 1.0)));

        Self { cmd_tx, events: evt_rx, ticket }
    }

    /// 播放指定网易云或本地歌曲，返回本次播放的递增编号（用于过滤过期消息）
    pub fn play(&self, db: i64, quality: Quality, local: Option<PathBuf>) -> u64 {
        let t = self.ticket.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.cmd_tx.send(InternalCmd::User(AudioCmd::Play { db, quality, local }, t));
        t
    }

    pub fn prefetch(&self, db: i64, quality: Quality) {
        let _ = self.cmd_tx.send(InternalCmd::User(AudioCmd::Prefetch { db, quality }, 0));
    }

    pub fn pause(&self) {
        let _ = self.cmd_tx.send(InternalCmd::User(AudioCmd::Pause, 0));
    }

    pub fn resume(&self) {
        let _ = self.cmd_tx.send(InternalCmd::User(AudioCmd::Resume, 0));
    }

    pub fn seek(&self, seconds: f32) {
        let _ = self.cmd_tx.send(InternalCmd::User(AudioCmd::Seek(seconds), 0));
    }

    pub fn set_volume(&self, volume: f32) {
        let _ = self.cmd_tx.send(InternalCmd::User(AudioCmd::Volume(volume.clamp(0.0, 1.0)), 0));
    }

    pub fn stop(&self) {
        let t = self.ticket.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.cmd_tx.send(InternalCmd::User(AudioCmd::Stop, t));
    }
}

#[derive(Clone, PartialEq, Eq)]
struct OutputKey {
    name: String,
    channels: u16,
    sample_rate: u32,
}

fn default_output() -> Option<(rodio::cpal::Device, OutputKey)> {
    let device = rodio::cpal::default_host().default_output_device()?;
    let name = device.name().ok()?;
    let cfg = device.default_output_config().ok();
    let key = OutputKey {
        name,
        channels: cfg.as_ref().map_or(0, |c| c.channels()),
        sample_rate: cfg.as_ref().map_or(0, |c| c.sample_rate().0),
    };
    Some((device, key))
}

fn open_initial_output(evt_tx: &Sender<EngineEvent>) -> (Option<(OutputStream, OutputStreamHandle)>, Option<OutputKey>) {
    if let Some((device, key)) = default_output()
        && let Ok(pair) = OutputStream::try_from_device(&device)
    {
        return (Some(pair), Some(key));
    }
    match OutputStream::try_default() {
        Ok(pair) => (Some(pair), default_output().map(|(_, key)| key)),
        Err(err) => {
            let _ = evt_tx.send(EngineEvent::Error(format!("无法打开音频输出设备：{err}")));
            (None, None)
        }
    }
}

fn build_sink(
    handle: &OutputStreamHandle,
    bytes: &Arc<[u8]>,
    volume: f32,
    seek_to: Option<f32>,
    want_playing: bool,
) -> Result<(Sink, Option<f32>), String> {
    let source = Decoder::new(Cursor::new(bytes.clone())).map_err(|err| format!("音频解码失败：{err}"))?;
    let duration = source.total_duration().map(|d| d.as_secs_f32());
    let new_sink = Sink::try_new(handle).map_err(|err| format!("无法创建播放通道：{err}"))?;
    if let Some(sec) = seek_to.filter(|&s| s > 0.05) {
        // 先静音再跳转，切设备续播时避免开头冒出几毫秒杂音
        new_sink.set_volume(0.0);
        new_sink.append(source);
        let _ = new_sink.try_seek(Duration::from_secs_f32(sec));
        new_sink.set_volume(volume);
    } else {
        new_sink.set_volume(volume);
        new_sink.append(source);
    }
    if !want_playing {
        new_sink.pause();
    }
    Ok((new_sink, duration))
}

/// 检查系统默认输出设备是否变化（插拔耳机、蓝牙切换、任务栏切输出），自动无感迁移流到新设备
#[allow(clippy::too_many_arguments)]
fn sync_output_device(
    stream: &mut Option<(OutputStream, OutputStreamHandle)>,
    active_output: &mut Option<OutputKey>,
    sink: &mut Option<Sink>,
    current_bytes: Option<&Arc<[u8]>>,
    active_ticket: Option<u64>,
    volume: f32,
    want_playing: bool,
    pending_seek: &mut Option<f32>,
    last_pos: &mut f32,
    evt_tx: &Sender<EngineEvent>,
    notify: bool,
) {
    let Some((device, key)) = default_output() else {
        if stream.is_some() {
            if let Some(s) = sink.take() {
                *last_pos = s.get_pos().as_secs_f32();
                s.stop();
            }
            *pending_seek = Some(*last_pos);
            *stream = None;
            *active_output = None;
        }
        return;
    };
    if stream.is_some() && active_output.as_ref() == Some(&key) {
        return;
    }

    let resume_pos = sink.as_ref().map(|s| s.get_pos().as_secs_f32()).or(*pending_seek).unwrap_or(*last_pos);
    *last_pos = resume_pos;
    if let Some(s) = sink.take() {
        s.stop();
    }
    *stream = None;

    match OutputStream::try_from_device(&device) {
        Ok((new_stream, handle)) => {
            if let (Some(_), Some(bytes)) = (active_ticket, current_bytes)
                && let Ok((rebuilt, _)) = build_sink(&handle, bytes, volume, Some(resume_pos), want_playing)
            {
                *sink = Some(rebuilt);
                *pending_seek = None;
            }
            *stream = Some((new_stream, handle));
            let changed = active_output.as_ref() != Some(&key);
            *active_output = Some(key.clone());
            if notify && changed {
                let _ = evt_tx.send(EngineEvent::OutputChanged(key.name));
            }
        }
        Err(_) => {
            // 新设备（例如刚连上的蓝牙耳机）可能还在初始化，保留进度待下一次轮询重连
            *active_output = None;
            *pending_seek = Some(resume_pos);
        }
    }
}

fn audio_worker(cmd_rx: Receiver<InternalCmd>, load_tx: Sender<LoaderJob>, evt_tx: Sender<EngineEvent>, mut volume: f32) {
    let (mut stream, mut active_output) = open_initial_output(&evt_tx);
    let mut sink: Option<Sink> = None;
    let mut current_bytes: Option<Arc<[u8]>> = None;
    let mut current_ticket: u64 = 0;
    let mut current_db: i64 = 0;
    let mut active_ticket: Option<u64> = None;
    let mut want_playing = false;
    let mut pending_seek: Option<f32> = None;
    let mut last_pos: f32 = 0.0;
    let mut last_device_check = Instant::now();

    loop {
        match cmd_rx.recv_timeout(Duration::from_millis(80)) {
            Ok(InternalCmd::User(cmd, ticket)) => match cmd {
                AudioCmd::Play { db, quality, local } => {
                    current_ticket = ticket;
                    current_db = db;
                    current_bytes = None;
                    active_ticket = None;
                    want_playing = true;
                    pending_seek = None;
                    last_pos = 0.0;
                    if let Some(s) = sink.take() {
                        s.stop();
                    }
                    let _ = evt_tx.send(EngineEvent::Buffering { ticket });
                    let _ = load_tx.send(LoaderJob::Play { ticket, db, quality, local });
                }
                AudioCmd::Prefetch { db, quality } => {
                    let _ = load_tx.send(LoaderJob::Prefetch { db, quality });
                }
                AudioCmd::Pause => {
                    want_playing = false;
                    if let Some(s) = &sink {
                        s.pause();
                    }
                }
                AudioCmd::Resume => {
                    want_playing = true;
                    if let Some(s) = &sink {
                        s.play();
                    }
                }
                AudioCmd::Seek(seconds) => {
                    let target = seconds.max(0.0);
                    last_pos = target;
                    if let Some(s) = &sink {
                        let _ = s.try_seek(Duration::from_secs_f32(target));
                    } else {
                        pending_seek = Some(target);
                    }
                }
                AudioCmd::Volume(v) => {
                    volume = v.clamp(0.0, 1.0);
                    if let Some(s) = &sink {
                        s.set_volume(volume);
                    }
                }
                AudioCmd::Stop => {
                    current_ticket = ticket;
                    current_bytes = None;
                    active_ticket = None;
                    want_playing = false;
                    pending_seek = None;
                    last_pos = 0.0;
                    if let Some(s) = sink.take() {
                        s.stop();
                    }
                }
            },
            Ok(InternalCmd::Loaded { ticket, bytes, trial }) => {
                if ticket != current_ticket {
                    continue;
                }
                sync_output_device(
                    &mut stream,
                    &mut active_output,
                    &mut sink,
                    None,
                    None,
                    volume,
                    want_playing,
                    &mut pending_seek,
                    &mut last_pos,
                    &evt_tx,
                    false,
                );
                last_device_check = Instant::now();
                current_bytes = Some(bytes.clone());
                let Some((_, handle)) = &stream else {
                    let _ = evt_tx.send(EngineEvent::Error("没有可用的音频输出设备".into()));
                    continue;
                };
                match build_sink(handle, &bytes, volume, pending_seek.take(), want_playing) {
                    Ok((new_sink, duration)) => {
                        sink = Some(new_sink);
                        active_ticket = Some(ticket);
                        let _ = evt_tx.send(EngineEvent::Started { ticket, db: current_db, duration, trial });
                    }
                    Err(reason) => {
                        let _ = evt_tx.send(EngineEvent::Unavailable { ticket, reason });
                    }
                }
            }
            Ok(InternalCmd::Failed { ticket, reason }) => {
                if ticket == current_ticket {
                    let _ = evt_tx.send(EngineEvent::Unavailable { ticket, reason });
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }

        // 周期检测 Windows 默认播放设备变化，插拔耳机立即自动切换输出通道
        if last_device_check.elapsed() >= DEVICE_POLL_INTERVAL {
            last_device_check = Instant::now();
            sync_output_device(
                &mut stream,
                &mut active_output,
                &mut sink,
                current_bytes.as_ref(),
                active_ticket,
                volume,
                want_playing,
                &mut pending_seek,
                &mut last_pos,
                &evt_tx,
                true,
            );
        }

        // 定期汇报真实播放进度，并检测曲目自然播完
        if let (Some(ticket), Some(s)) = (active_ticket, &sink) {
            if s.empty() {
                active_ticket = None;
                current_bytes = None;
                let _ = evt_tx.send(EngineEvent::Ended { ticket });
            } else {
                let pos = s.get_pos().as_secs_f32();
                last_pos = pos;
                let _ = evt_tx.send(EngineEvent::Progress {
                    ticket,
                    position: pos,
                    playing: !s.is_paused(),
                });
            }
        }
    }
}

fn loader_worker(
    session: Session,
    rx: Receiver<LoaderJob>,
    cmd_tx: Sender<InternalCmd>,
    wave_tx: Sender<(i64, Arc<[u8]>)>,
    latest_ticket: Arc<AtomicU64>,
) {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).build().into();
    let audio_dir = audio_cache_dir();
    if let Some(dir) = &audio_dir {
        let _ = std::fs::create_dir_all(dir);
    }

    while let Ok(first) = rx.recv() {
        // 如果队列里已经堆了更新的点歌请求，只处理最新的一条，旧的直接跳过
        let mut play_job: Option<(u64, i64, Quality, Option<PathBuf>)> = None;
        let mut prefetch_job: Option<(i64, Quality)> = None;
        let mut absorb = |job: LoaderJob| match job {
            LoaderJob::Play { ticket, db, quality, local } => play_job = Some((ticket, db, quality, local)),
            LoaderJob::Prefetch { db, quality } => prefetch_job = Some((db, quality)),
        };
        absorb(first);
        while let Ok(more) = rx.try_recv() {
            absorb(more);
        }

        if let Some((ticket, db, quality, local)) = play_job {
            if ticket != latest_ticket.load(Ordering::SeqCst) {
                continue;
            }
            let loaded = match local {
                Some(path) => std::fs::read(&path).map(|bytes| (bytes, false)).map_err(|e| format!("无法读取本地音频：{e}")),
                None => fetch_audio(&agent, &session, audio_dir.as_deref(), db, quality),
            };
            match loaded {
                Ok((bytes, trial)) => {
                    if ticket == latest_ticket.load(Ordering::SeqCst) {
                        let shared: Arc<[u8]> = Arc::from(bytes);
                        let _ = wave_tx.send((db, shared.clone()));
                        let _ = cmd_tx.send(InternalCmd::Loaded { ticket, bytes: shared, trial });
                    }
                }
                Err(reason) => {
                    let _ = cmd_tx.send(InternalCmd::Failed { ticket, reason });
                }
            }
            continue;
        }

        if let Some((db, quality)) = prefetch_job {
            let ticket_before = latest_ticket.load(Ordering::SeqCst);
            if let Some(dir) = &audio_dir
                && audio_cache_path(dir, db, quality).exists()
            {
                continue;
            }
            // 预取不阻塞用户，如果期间用户切歌了就放弃这次预取
            if ticket_before == latest_ticket.load(Ordering::SeqCst)
                && let Ok((bytes, _)) = fetch_audio(&agent, &session, audio_dir.as_deref(), db, quality)
            {
                let _ = wave_tx.send((db, Arc::from(bytes)));
            }
        }
    }
}

fn fetch_audio(
    agent: &ureq::Agent,
    session: &Session,
    cache_dir: Option<&Path>,
    db: i64,
    quality: Quality,
) -> Result<(Vec<u8>, bool), String> {
    if let Some(dir) = cache_dir {
        let path = audio_cache_path(dir, db, quality);
        if let Ok(bytes) = std::fs::read(&path)
            && !bytes.is_empty()
        {
            return Ok((bytes, false));
        }
    }

    let track = session
        .track_url(db, quality)?
        .ok_or_else(|| "暂无版权或需要黑胶 VIP".to_string())?;
    let mut response = agent
        .get(&track.url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| format!("下载音频失败：{e}"))?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(128 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| format!("读取音频数据失败：{e}"))?;
    if bytes.is_empty() {
        return Err("音频内容为空".into());
    }
    // 完整音频写入本地缓存，试听片段不污染正式缓存
    if !track.trial
        && let Some(dir) = cache_dir
    {
        let path = audio_cache_path(dir, db, quality);
        let _ = std::fs::write(&path, &bytes);
        prune_cache(dir, CACHE_LIMIT_BYTES, CACHE_TARGET_BYTES);
    }
    Ok((bytes, track.trial))
}

fn audio_cache_dir() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("tuns").join("cache").join("audio"))
}

fn waveform_cache_dir() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("tuns").join("cache").join("waveforms"))
}

fn audio_cache_path(dir: &Path, db: i64, quality: Quality) -> PathBuf {
    dir.join(format!("{db}_{}.bin", quality.level()))
}

fn prune_cache(dir: &Path, limit: u64, target: u64) {
    let mut files: Vec<(PathBuf, u64, SystemTime)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            Some((entry.path(), meta.len(), modified))
        })
        .collect();
    let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
    if total <= limit {
        return;
    }
    files.sort_by_key(|(_, _, time)| *time);
    for (path, len, _) in files {
        if total <= target {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

fn waveform_worker(rx: Receiver<(i64, Arc<[u8]>)>, evt_tx: Sender<EngineEvent>) {
    let dir = waveform_cache_dir();
    if let Some(dir) = &dir {
        let _ = std::fs::create_dir_all(dir);
    }
    while let Ok((db, bytes)) = rx.recv() {
        let cache = dir.as_ref().map(|d| d.join(format!("{db}.json")));
        if let Some(bars) = cache
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<Vec<f32>>(&s).ok())
            .filter(|v| v.len() == BARS)
        {
            let _ = evt_tx.send(EngineEvent::Waveform { db, bars });
            continue;
        }
        if let Some(bars) = compute_waveform(bytes) {
            if let Some(path) = cache
                && let Ok(text) = serde_json::to_string(&bars)
            {
                let _ = std::fs::write(path, text);
            }
            let _ = evt_tx.send(EngineEvent::Waveform { db, bars });
        }
    }
}

/// 解码计算 56 段真实 RMS 能量波形：按实际解码样本分块统计，不依赖可能不准的时长元数据
fn compute_waveform(bytes: Arc<[u8]>) -> Option<Vec<f32>> {
    let source = Decoder::new(Cursor::new(bytes)).ok()?;
    let rate = source.sample_rate().max(1) as usize;
    let channels = source.channels().max(1) as usize;
    // 每 0.05 秒记一块能量（5 分钟歌仅 6000 个浮点数 ≈ 24 KB），最后再均匀映射到 56 根
    let step = 4usize;
    let block_samples = (rate * channels / 20 / step).max(16);
    let mut blocks = Vec::new();
    let (mut sum_sq, mut count) = (0.0f64, 0usize);
    for sample in source.convert_samples::<f32>().step_by(step) {
        let s = sample as f64;
        sum_sq += s * s;
        count += 1;
        if count >= block_samples {
            blocks.push((sum_sq / count as f64).sqrt() as f32);
            (sum_sq, count) = (0.0, 0);
        }
    }
    if count > 0 {
        blocks.push((sum_sq / count as f64).sqrt() as f32);
    }
    if blocks.is_empty() {
        return None;
    }
    let raw: Vec<f32> = (0..BARS)
        .map(|i| {
            let from = i * blocks.len() / BARS;
            let to = ((i + 1) * blocks.len() / BARS).max(from + 1).min(blocks.len());
            blocks[from..to].iter().sum::<f32>() / (to - from) as f32
        })
        .collect();
    Some(normalize_bars(&raw))
}

fn normalize_bars(raw: &[f32]) -> Vec<f32> {
    let mut sorted = raw.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let peak = sorted.get((sorted.len() * 95 / 100).min(sorted.len().saturating_sub(1))).copied().unwrap_or(0.0).max(1e-4);
    raw.iter().map(|&v| ((v / peak).clamp(0.0, 1.0).powf(0.75) * 0.90 + 0.10).clamp(0.08, 1.0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_waveform_into_visible_range() {
        let raw: Vec<f32> = (0..BARS).map(|i| i as f32 / BARS as f32).collect();
        let bars = normalize_bars(&raw);
        assert_eq!(bars.len(), BARS);
        assert!(bars.iter().all(|&v| (0.08..=1.0).contains(&v)));
        assert!(bars[BARS - 1] > bars[0] + 0.5);
    }

    #[test]
    fn computes_waveform_from_generated_wav() {
        // 生成一段 1 秒的最小 WAV：前半段轻，后半段响
        let rate = 8000u32;
        let samples = rate as usize;
        let data_bytes = (samples * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..samples {
            let amp = if i < samples / 2 { 0.15 } else { 0.85 };
            let v = ((i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * amp * 32000.0) as i16;
            wav.extend_from_slice(&v.to_le_bytes());
        }
        let bars = compute_waveform(Arc::from(wav)).expect("应能算出波形");
        assert_eq!(bars.len(), BARS);
        let first_half: f32 = bars[..BARS / 2].iter().sum::<f32>() / (BARS / 2) as f32;
        let second_half: f32 = bars[BARS / 2..].iter().sum::<f32>() / (BARS / 2) as f32;
        assert!(second_half > first_half + 0.3, "first={first_half}, second={second_half}");
    }
}
