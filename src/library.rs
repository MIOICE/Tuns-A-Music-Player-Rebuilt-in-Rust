//! 歌曲和歌单。

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

#[derive(Debug, Clone, PartialEq)]
pub struct Song {
    /// 歌曲唯一编号（网易云为正数 song id，本地文件为负数路径哈希）
    pub db: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub seconds: u32,
    pub liked: bool,
    /// 专辑封面图链接（网易云曲目提供）
    pub cover_url: Option<String>,
    /// 本地音频文件路径（本地曲目提供，可直接离线解码、读内嵌封面与同名 .lrc）
    pub local_path: Option<PathBuf>,
}

impl Song {
    /// 同一张专辑共用封面
    pub fn cover(&self) -> String {
        if let Some(url) = &self.cover_url
            && !url.is_empty()
        {
            return url.clone();
        }
        if let Some(path) = &self.local_path {
            if !self.album.is_empty() {
                return format!("local:{}|{}", self.artist, self.album);
            }
            return format!("local:{}", path.to_string_lossy());
        }
        format!("{}|{}", self.artist, self.album)
    }
}

#[derive(Debug, Clone)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    /// 每一项是歌曲在 `Library::songs` 里的位置
    pub songs: Vec<usize>,
    pub loaded: bool,
}

impl Playlist {
    pub fn empty(id: String, name: String) -> Self {
        Self { id, name, songs: Vec::new(), loaded: false }
    }
}

#[derive(Default)]
pub struct Library {
    pub songs: Vec<Song>,
    pub playlists: Vec<Playlist>,
    known: HashMap<i64, usize>,
    /// 网易云全站搜索的状态与结果
    pub cloud_query: String,
    pub cloud_results: Vec<usize>,
    pub cloud_loading: bool,
    /// 内容每变一次加一，界面据此决定要不要重画
    pub version: u32,
}

impl Library {
    /// 收下一首歌，返回它的位置；已经有了就更新
    pub fn add(&mut self, song: Song) -> usize {
        self.version += 1;
        if let Some(&at) = self.known.get(&song.db) {
            self.songs[at] = song;
            return at;
        }
        self.known.insert(song.db, self.songs.len());
        self.songs.push(song);
        self.songs.len() - 1
    }

    /// 收下最新的歌单目录：改名、添加新歌单，已有歌单的位置不变；网易云歌单排在本地歌单前面
    pub fn catalogue(&mut self, fresh: Vec<Playlist>) {
        for list in fresh {
            match self.playlists.iter_mut().find(|old| old.id == list.id) {
                Some(old) if old.name == list.name => continue,
                Some(old) => old.name = list.name,
                None => {
                    let at = self
                        .playlists
                        .iter()
                        .position(|old| old.id.starts_with(crate::local::LOCAL_PREFIX))
                        .unwrap_or(self.playlists.len());
                    self.playlists.insert(at, list);
                }
            }
            self.version += 1;
        }
    }

    pub fn fill(&mut self, playlist: &str, songs: Vec<Song>) {
        let songs = songs.into_iter().map(|song| self.add(song)).collect();
        if let Some(list) = self.playlists.iter_mut().find(|list| list.id == playlist) {
            (list.songs, list.loaded) = (songs, true);
            self.version += 1;
        }
    }

    /// 替换全部本地文件夹歌单（不影响网易云歌单）
    pub fn replace_local(&mut self, prefix: &str, fresh: Vec<(Playlist, Vec<Song>)>) {
        self.playlists.retain(|list| !list.id.starts_with(prefix));
        for (mut list, songs) in fresh {
            list.songs = songs.into_iter().map(|song| self.add(song)).collect();
            list.loaded = true;
            self.playlists.push(list);
        }
        self.version += 1;
    }

    /// 移除全部网易云歌单（退出登录时保留本地歌单）
    pub fn clear_remote(&mut self, local_prefix: &str) {
        self.playlists.retain(|list| list.id.starts_with(local_prefix));
        self.cloud_query.clear();
        self.cloud_results.clear();
        self.cloud_loading = false;
        self.version += 1;
    }

    /// 记录全站搜索的结果
    pub fn set_cloud_results(&mut self, query: String, songs: Vec<Song>) {
        self.cloud_query = query;
        self.cloud_results = songs.into_iter().map(|song| self.add(song)).collect();
        self.cloud_loading = false;
        self.version += 1;
    }

    pub fn begin_cloud_search(&mut self, query: String) {
        self.cloud_query = query;
        self.cloud_results.clear();
        self.cloud_loading = true;
        self.version += 1;
    }

    pub fn find(&self, playlist: &str) -> Option<usize> {
        self.playlists.iter().position(|list| list.id == playlist)
    }

    /// 某首歌在哪个歌单的第几首
    pub fn locate(&self, song: usize) -> Option<(&str, usize)> {
        self.playlists.iter().find_map(|list| {
            let index = list.songs.iter().position(|&s| s == song)?;
            Some((list.id.as_str(), index))
        })
    }

    /// 在所有歌单里找歌，歌名最匹配的排前面。空格隔开的每个词都要出现
    pub fn search(&self, query: &str) -> Vec<usize> {
        let words: Vec<String> = query.split_whitespace().map(fold).collect();
        if words.is_empty() {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        let mut found: Vec<(u8, usize)> = Vec::new();
        for &song in self.playlists.iter().flat_map(|list| &list.songs) {
            if !seen.insert(song) {
                continue;
            }
            let item = &self.songs[song];
            let (title, artist, album) = (fold(&item.title), fold(&item.artist), fold(&item.album));
            if words.iter().all(|word| title.contains(word) || artist.contains(word) || album.contains(word)) {
                let rank = if title.starts_with(&words[0]) { 0 } else if title.contains(&words[0]) { 1 } else { 2 };
                found.push((rank, song));
            }
        }
        found.sort_by_key(|&(rank, _)| rank);
        found.into_iter().map(|(_, song)| song).collect()
    }

    /// 歌单总时长（分钟）
    pub fn minutes(&self, songs: &[usize]) -> u32 {
        songs.iter().map(|&song| self.songs[song].seconds).sum::<u32>() / 60
    }

    /// 演示数据，测试、截图和 `--demo` 时用
    pub fn demo() -> Self {
        let mut library = Self::default();
        let songs = [
            ("远山", "林间", "清晨六点", 232), ("灯塔来信", "北岸", "潮汐表", 225), ("正午的风", "林间", "正午", 198),
            ("雨落湖面", "北岸", "雨季", 250), ("纸船", "小满", "单曲", 176), ("橘色海岸", "长街", "日落之前", 214),
            ("晚归", "长街", "日落之前", 241), ("夜航", "星图", "北纬四十度", 208), ("雾中芦苇", "林间", "清晨六点", 263),
            ("屋檐", "小满", "听雨", 187), ("守灯人", "北岸", "潮汐表", 305), ("返程", "星图", "北纬四十度", 229),
            ("编译中", "零点", "终端", 193), ("第三杯咖啡", "零点", "终端", 171), ("白噪音", "屋顶", "专注", 420),
            ("缩进", "零点", "终端", 204), ("提交", "屋顶", "专注", 238), ("月光邮局", "小满", "听雨", 256),
            ("深海", "星图", "静", 312), ("晚安，灯塔", "北岸", "潮汐表", 274),
        ];
        let song = |(i, (title, artist, album, seconds)): (usize, (&str, &str, &str, u32))| Song {
            db: i as i64 + 1,
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            seconds,
            liked: i % 4 == 1,
            cover_url: None,
            local_path: None,
        };
        let songs: Vec<Song> = songs.into_iter().enumerate().map(song).collect();
        let lists: [(&str, &[usize]); 3] = [
            ("湖边清晨", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
            ("写代码专用", &[7, 12, 2, 13, 5, 14, 15, 1, 16, 0]),
            ("睡前", &[3, 17, 10, 18, 7, 9, 19, 8]),
        ];
        library.catalogue(lists.iter().map(|(name, _)| Playlist::empty((*name).into(), (*name).into())).collect());
        for (name, picks) in lists {
            library.fill(name, picks.iter().map(|&i| songs[i].clone()).collect());
        }
        library
    }
}

/// 忽略大小写、全角半角和字母上的符号，搜 “briet” 也能找到 “BRÍET”
fn fold(text: &str) -> String {
    text.nfkd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_is_forgiving_and_ranks_titles_first() {
        let mut library = Library::demo();
        library.songs[3].artist = "BRÍET".into();
        library.songs[5].album = "灯塔".into();
        assert_eq!(library.search("briet"), [3]);
        assert_eq!(library.search("ＢＲＩＥＴ 湖"), [3]);
        // 《灯塔来信》歌名开头就是，《晚安，灯塔》歌名里有，《橘色海岸》只有专辑名有
        assert_eq!(library.search("灯塔"), [1, 19, 5]);
        assert!(library.search("不存在").is_empty());
    }

    #[test]
    fn the_same_song_in_two_playlists_is_stored_once() {
        let library = Library::demo();
        assert_eq!(library.songs.len(), 20);
        let night = library.playlists[0].songs[7];
        assert_eq!(library.songs[night].title, "夜航");
        assert!(library.playlists[1].songs.contains(&night));
    }

    #[test]
    fn refreshing_keeps_playlists_in_place() {
        let mut library = Library::demo();
        let fresh = ["新歌单", "睡前", "湖边清晨"].map(|id| Playlist::empty(id.into(), format!("{id}!")));
        library.catalogue(fresh.into());
        let names: Vec<_> = library.playlists.iter().map(|list| list.name.as_str()).collect();
        assert_eq!(names, ["湖边清晨!", "写代码专用", "睡前!", "新歌单!"]);
        assert_eq!(library.playlists[0].songs.len(), 12);
    }
}
