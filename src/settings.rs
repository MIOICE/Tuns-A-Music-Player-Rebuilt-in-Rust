//! 记住用户的选择，下次打开时恢复。

use crate::player::Mode;
use serde_json::{Value, json};
use std::path::PathBuf;

/// 网易云请求的音质档位
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Quality {
    /// 极高（320kbps MP3，切歌最快，非 VIP 自动降级）
    #[default]
    Exhigh,
    /// 无损（FLAC，需要黑胶 VIP）
    Lossless,
    /// 标准（128kbps）
    Standard,
}

impl Quality {
    pub const ALL: [Quality; 3] = [Quality::Exhigh, Quality::Lossless, Quality::Standard];

    pub fn name(self) -> &'static str {
        match self {
            Quality::Exhigh => "极高 320k",
            Quality::Lossless => "无损 FLAC",
            Quality::Standard => "标准 128k",
        }
    }

    pub fn level(self) -> &'static str {
        match self {
            Quality::Exhigh => "exhigh",
            Quality::Lossless => "lossless",
            Quality::Standard => "standard",
        }
    }

    pub fn encode_type(self) -> &'static str {
        match self {
            Quality::Lossless => "flac",
            Quality::Exhigh | Quality::Standard => "mp3",
        }
    }

    pub fn following(self) -> Quality {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub frosted: bool,
    pub lyrics: bool,
    /// 磨砂风歌词是否显示网易云中文翻译
    pub translation: bool,
    pub mode: Mode,
    pub quality: Quality,
    /// 播放音量 0.0 ~ 1.0
    pub volume: f32,
    pub muted: bool,
    /// 点关闭按钮时是否隐藏到系统托盘继续放歌
    pub close_to_tray: bool,
    /// 上次选的歌单与歌曲编号（启动时停在暂停态恢复）
    pub playlist: Option<String>,
    pub last_song: Option<i64>,
    /// 自定义本地音乐目录（None 时自动探测同目录或 E:\tuns\music）
    pub music_dir: Option<String>,
    /// 本地音乐的红心收藏路径
    pub local_likes: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            frosted: false,
            lyrics: false,
            translation: true,
            mode: Mode::default(),
            quality: Quality::default(),
            volume: 1.0,
            muted: false,
            close_to_tray: false,
            playlist: None,
            last_song: None,
            music_dir: None,
            local_likes: Vec::new(),
        }
    }
}

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("tuns").join("settings.json"))
}

/// 程序万一出错退出，把原因记到 %LOCALAPPDATA%\tuns\logs\crash.log，方便查找
pub fn log_crashes() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(local) = dirs::data_local_dir() {
            let folder = local.join("tuns").join("logs");
            let _ = std::fs::create_dir_all(&folder);
            let when = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs());
            let trace = std::backtrace::Backtrace::force_capture();
            if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(folder.join("crash.log")) {
                let _ = std::io::Write::write_all(&mut file, format!("[{when}] {info}\n{trace}\n\n").as_bytes());
            }
        }
        usual(info);
    }));
}

impl Settings {
    pub fn load() -> Self {
        let text = path().and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default();
        Self::parse(&text)
    }

    /// 文件缺失或损坏时用默认值
    fn parse(text: &str) -> Self {
        let value: Value = serde_json::from_str(text).unwrap_or_default();
        let on = |name: &str, default: bool| value[name].as_bool().unwrap_or(default);
        let mode = value["mode"].as_u64().and_then(|at| Mode::ALL.get(at as usize)).copied().unwrap_or_default();
        let quality = value["quality"].as_u64().and_then(|at| Quality::ALL.get(at as usize)).copied().unwrap_or_default();
        let volume = value["volume"].as_f64().map(|v| (v as f32).clamp(0.0, 1.0)).unwrap_or(1.0);
        let local_likes = value["local_likes"]
            .as_array()
            .map(|arr| arr.iter().filter_map(Value::as_str).map(Into::into).collect())
            .unwrap_or_default();
        Self {
            frosted: on("frosted", false),
            lyrics: on("lyrics", false),
            translation: on("translation", true),
            mode,
            quality,
            volume,
            muted: on("muted", false),
            close_to_tray: on("close_to_tray", false),
            playlist: value["playlist"].as_str().map(Into::into),
            last_song: value["last_song"].as_i64(),
            music_dir: value["music_dir"].as_str().map(Into::into),
            local_likes,
        }
    }

    fn text(&self) -> String {
        json!({
            "frosted": self.frosted,
            "lyrics": self.lyrics,
            "translation": self.translation,
            "mode": self.mode as usize,
            "quality": self.quality as usize,
            "volume": (self.volume * 100.0).round() / 100.0,
            "muted": self.muted,
            "close_to_tray": self.close_to_tray,
            "playlist": self.playlist,
            "last_song": self.last_song,
            "music_dir": self.music_dir,
            "local_likes": self.local_likes,
        })
        .to_string()
    }

    pub fn save(&self) {
        if let Some(path) = path() {
            let _ = path.parent().map(std::fs::create_dir_all);
            let _ = std::fs::write(path, self.text());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_a_round_trip_and_damage() {
        let settings = Settings {
            frosted: true,
            lyrics: false,
            translation: false,
            mode: Mode::Shuffle,
            quality: Quality::Lossless,
            volume: 0.65,
            muted: true,
            close_to_tray: true,
            playlist: Some("ABC".into()),
            last_song: Some(347230),
            music_dir: Some(r"E:\tuns\music".into()),
            local_likes: vec![r"e:\tuns\music\a.flac".into()],
        };
        assert_eq!(Settings::parse(&settings.text()), settings);
        assert_eq!(Settings::parse("{坏了"), Settings::default());
    }
}
