//! 本地音乐文件夹扫描与元数据读取（lofty + walkdir + rfd）：
//! 可与网易云歌单并存，给无版权灰歌或本地无损收藏提供离线兜底。

use crate::library::{Playlist, Song};
use lofty::prelude::{Accessor, AudioFile, TaggedFileExt};
use std::{
    collections::{BTreeMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

pub const LOCAL_PREFIX: &str = "__local__";
const AUDIO_EXTS: &[&str] = &["mp3", "flac", "m4a", "aac", "ogg", "wav"];
const COVER_NAMES: &[&str] = &["cover.jpg", "cover.png", "folder.jpg", "folder.png", "front.jpg", "front.png"];

/// 规范化路径键，用来记录本地红心和生成稳定的负数歌曲编号
pub fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_ascii_lowercase()
}

/// 稳定的负数歌曲编号，绝不与网易云正数 song id 冲突
pub fn local_db(path: &Path) -> i64 {
    let mut hasher = DefaultHasher::new();
    path_key(path).hash(&mut hasher);
    let positive = (hasher.finish() & 0x7FFF_FFFF_FFFF_FFFF).max(1) as i64;
    -positive
}

/// 默认本地音乐目录：优先同目录 / 上级目录下的 `music`（如 `E:\tuns\music`）
pub fn default_music_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("music"));
        if let Some(parent) = dir.parent() {
            candidates.push(parent.join("music"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("music"));
    }
    candidates.into_iter().find(|p| p.is_dir())
}

/// 递归扫描本地音乐文件夹：生成「本地音乐」总歌单 + 每个含曲目的子文件夹歌单
pub fn scan_dir(root: &Path, liked: &HashSet<String>) -> Vec<(Playlist, Vec<Song>)> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut files: Vec<PathBuf> = WalkDir::new(root)
        .follow_links(true)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file() && is_audio(e.path()))
        .map(|e| e.into_path())
        .collect();
    files.sort();
    if files.is_empty() {
        return Vec::new();
    }

    let mut all = Vec::with_capacity(files.len());
    let mut folders: BTreeMap<String, Vec<Song>> = BTreeMap::new();
    for path in files {
        let song = read_song(&path, root, liked);
        if let Ok(rel) = path.strip_prefix(root)
            && let Some(first) = rel.components().next()
            && rel.components().count() > 1
        {
            let folder = first.as_os_str().to_string_lossy().to_string();
            folders.entry(folder).or_default().push(song.clone());
        }
        all.push(song);
    }

    let mut result = vec![(Playlist::empty(LOCAL_PREFIX.into(), "本地音乐".into()), all)];
    for (folder, songs) in folders {
        let id = format!("{LOCAL_PREFIX}:{folder}");
        result.push((Playlist::empty(id, format!("本地 · {folder}")), songs));
    }
    result
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| AUDIO_EXTS.iter().any(|&ok| ext.eq_ignore_ascii_case(ok)))
}

fn read_song(path: &Path, root: &Path, liked: &HashSet<String>) -> Song {
    let fallback_title = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "未知曲目".into());
    let fallback_album = path
        .parent()
        .filter(|p| *p != root)
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    let (mut title, mut artist, mut album, mut seconds) = (fallback_title, "本地音乐".to_string(), fallback_album, 0u32);
    if let Ok(tagged) = lofty::read_from_path(path) {
        seconds = tagged.properties().duration().as_secs() as u32;
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(t) = tag.title().filter(|s| !s.trim().is_empty()) {
                title = t.trim().to_string();
            }
            if let Some(a) = tag.artist().filter(|s| !s.trim().is_empty()) {
                artist = a.trim().to_string();
            }
            if let Some(al) = tag.album().filter(|s| !s.trim().is_empty()) {
                album = al.trim().to_string();
            }
        }
    }

    Song {
        db: local_db(path),
        title,
        artist,
        album,
        seconds,
        liked: liked.contains(&path_key(path)),
        cover_url: None,
        local_path: Some(path.to_path_buf()),
    }
}

/// 优先读取音频内嵌封面，其次同目录常见封面图片
pub fn read_cover_bytes(path: &Path) -> Option<Vec<u8>> {
    if let Ok(tagged) = lofty::read_from_path(path)
        && let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag())
        && let Some(pic) = tag.pictures().first()
        && !pic.data().is_empty()
    {
        return Some(pic.data().to_vec());
    }
    let dir = path.parent()?;
    for name in COVER_NAMES {
        let candidate = dir.join(name);
        if let Ok(bytes) = std::fs::read(&candidate)
            && !bytes.is_empty()
        {
            return Some(bytes);
        }
    }
    None
}

/// 读取音频同目录的同名 `.lrc` 歌词文件
pub fn read_sidecar_lrc(path: &Path) -> Option<String> {
    let lrc = path.with_extension("lrc");
    let text = std::fs::read_to_string(lrc).ok()?;
    Some(text.trim_start_matches('\u{feff}').to_string())
}

/// 弹出 Windows 系统文件夹选择框（应在后台线程调用，避免卡住画面）
pub fn pick_music_folder(initial: Option<&Path>) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title("选择本地音乐文件夹");
    if let Some(dir) = initial.filter(|p| p.is_dir()) {
        dialog = dialog.set_directory(dir);
    }
    dialog.pick_folder()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_subfolders_negative_ids_and_sidecar_lrc() {
        let root = std::env::temp_dir().join(format!("tuns-local-test-{}", std::process::id()));
        let sub = root.join("专注");
        std::fs::create_dir_all(&sub).unwrap();
        let wav = sub.join("rain.wav");
        // 最小有效 0.1 秒 WAV
        let rate = 8000u32;
        let samples = 800u32;
        let data = samples * 2;
        let mut buf = Vec::with_capacity(44 + data as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&rate.to_le_bytes());
        buf.extend_from_slice(&(rate * 2).to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data.to_le_bytes());
        buf.resize(44 + data as usize, 0);
        std::fs::write(&wav, &buf).unwrap();
        std::fs::write(sub.join("rain.lrc"), "\u{feff}[00:00.50]雨滴落下").unwrap();

        let liked: HashSet<String> = [path_key(&wav)].into_iter().collect();
        let lists = scan_dir(&root, &liked);
        assert_eq!(lists.len(), 2);
        assert_eq!(lists[0].0.id, LOCAL_PREFIX);
        assert_eq!(lists[1].0.name, "本地 · 专注");
        let song = &lists[0].1[0];
        assert!(song.db < 0);
        assert_eq!(song.title, "rain");
        assert!(song.liked);
        assert_eq!(read_sidecar_lrc(&wav).as_deref(), Some("[00:00.50]雨滴落下"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
