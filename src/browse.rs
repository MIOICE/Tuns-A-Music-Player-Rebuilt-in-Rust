//! 歌单页正在显示什么：某个歌单，或搜索结果；以及两者之间的切换。

use crate::{library::Library, motion::Spring};
use std::{collections::HashMap, rc::Rc};

pub const ROW: f32 = 44.0;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Playlist(usize),
    Search(String),
    /// 网易云全站搜索结果
    Cloud(String),
}

/// 一份歌曲列表
#[derive(Clone, PartialEq)]
pub struct Listing {
    pub source: Source,
    pub songs: Rc<Vec<usize>>,
}

impl Listing {
    fn new(library: &Library, source: Source) -> Self {
        let songs = match &source {
            Source::Playlist(at) => library.playlists.get(*at).map(|list| list.songs.clone()).unwrap_or_default(),
            Source::Search(query) => library.search(query),
            Source::Cloud(query) => {
                if library.cloud_query == *query { library.cloud_results.clone() } else { Vec::new() }
            }
        };
        Self { source, songs: Rc::new(songs) }
    }

    pub fn playlist(&self) -> Option<usize> {
        if let Source::Playlist(at) = self.source { Some(at) } else { None }
    }
}

pub struct Browse {
    /// 正在看（或正在进场）的列表
    pub current: Listing,
    /// 正在离场的列表
    pub previous: Listing,
    /// 0 = 刚开始切，1 = 切完
    pub switch: Spring,
    /// 搜索框里的字
    pub query: String,
    /// 内容每变一次加一，界面据此决定要不要重画
    pub stamp: u32,
    /// 搜索之前在看哪个歌单，清空搜索后回到那里
    pub home: usize,
    scrolls: HashMap<Source, f32>,
    seen: u32,
}

impl Browse {
    pub fn new() -> Self {
        let empty = Listing { source: Source::Playlist(0), songs: Rc::default() };
        Self {
            current: empty.clone(),
            previous: empty,
            switch: Spring::new(1.0, 7.0),
            query: String::new(),
            stamp: 0,
            home: 0,
            scrolls: HashMap::new(),
            seen: u32::MAX,
        }
    }

    pub fn switching(&self) -> bool {
        self.switch.moving()
    }

    /// 歌单读取完成或有变动时，更新正在显示的内容（不做动画）
    pub fn refresh(&mut self, library: &Library) {
        if self.seen != library.version {
            self.seen = library.version;
            if !library.playlists.is_empty() && self.home >= library.playlists.len() {
                self.home = 0;
            }
            if let Source::Playlist(at) = self.current.source
                && !library.playlists.is_empty()
                && at >= library.playlists.len()
            {
                self.current.source = Source::Playlist(0);
            }
            self.current = Listing::new(library, self.current.source.clone());
            self.previous = Listing::new(library, self.previous.source.clone());
            self.stamp += 1;
        }
    }

    pub fn open(&mut self, library: &Library, playlist: usize) {
        self.home = playlist;
        self.query.clear();
        self.show(Listing::new(library, Source::Playlist(playlist)));
    }

    /// 搜索框内容变了
    pub fn search(&mut self, library: &Library, query: String) {
        self.query = query;
        let words = self.query.trim();
        let source = if words.is_empty() { Source::Playlist(self.home) } else { Source::Search(words.to_string()) };
        self.show(Listing::new(library, source));
    }

    /// 切到网易云全站搜索结果
    pub fn cloud(&mut self, library: &Library, query: String) {
        self.query = query;
        let words = self.query.trim();
        let source = if words.is_empty() { Source::Playlist(self.home) } else { Source::Cloud(words.to_string()) };
        self.show(Listing::new(library, source));
    }

    /// 换成另一份列表。切换途中再换也要保持连贯，分三种情况
    fn show(&mut self, listing: Listing) {
        if listing == self.current {
            return;
        }
        self.stamp += 1;
        if self.switching() && listing == self.previous {
            // 反悔：两边互换，从当前进度倒着走
            std::mem::swap(&mut self.current, &mut self.previous);
            self.switch.reverse();
        } else if self.switching() && self.switch.value < 0.5 {
            // 新的还没怎么显出来：直接换掉它，旧的继续离场
            self.current = listing;
        } else {
            self.previous = std::mem::replace(&mut self.current, listing);
            self.switch.reverse();
        }
    }

    /// 某首歌在列表里的位置（相对列表顶部，已算上滚动）
    pub fn row_y(&self, listing: &Listing, song: usize) -> Option<f32> {
        let index = listing.songs.iter().position(|&s| s == song)?;
        Some(index as f32 * ROW - self.scroll(listing))
    }

    pub fn scroll(&self, listing: &Listing) -> f32 {
        self.scrolls.get(&listing.source).copied().unwrap_or(0.0)
    }

    pub fn set_scroll(&mut self, scroll: f32) {
        // 搜索词千变万化，只记正在看的那个
        self.scrolls.retain(|source, _| matches!(source, Source::Playlist(_)) || [&self.current.source, &self.previous.source].contains(&source));
        self.scrolls.insert(self.current.source.clone(), scroll);
    }

    /// 两边都有的歌才滑动
    pub fn shared(&self, song: usize) -> bool {
        self.current.songs.contains(&song) && self.previous.songs.contains(&song)
    }

    /// 共有的歌此刻离终点还差多远
    pub fn slide(&self, song: usize) -> f32 {
        if !self.switching() {
            return 0.0;
        }
        match (self.row_y(&self.previous, song), self.row_y(&self.current, song)) {
            (Some(from), Some(to)) => (from - to) * (1.0 - self.switch.value),
            _ => 0.0,
        }
    }

    /// 离场层、进场层的退场程度。平时两层都不显示，内容由主层画
    pub fn ghosts(&self) -> [f32; 2] {
        if !self.switching() {
            return [1.0, 1.0];
        }
        let s = self.switch.value;
        [(s / 0.65).clamp(0.0, 1.0), ((1.0 - s) / 0.65).clamp(0.0, 1.0)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 前两个歌单里都有的《夜航》
    const SHARED: usize = 7;

    fn start() -> (Library, Browse) {
        let library = Library::demo();
        let mut browse = Browse::new();
        browse.refresh(&library);
        (library, browse)
    }

    fn shown_y(browse: &Browse) -> f32 {
        browse.row_y(&browse.current, SHARED).unwrap() + browse.slide(SHARED)
    }

    fn finish(browse: &mut Browse) {
        (0..200).for_each(|_| browse.switch.tick(1.0 / 60.0));
        assert!(!browse.switching());
    }

    #[test]
    fn shared_songs_slide_from_old_place_to_new_place() {
        let (library, mut browse) = start();
        browse.set_scroll(30.0);
        let before = shown_y(&browse);
        browse.open(&library, 1);
        assert!(browse.shared(SHARED));
        assert!((shown_y(&browse) - before).abs() < 0.01);
        finish(&mut browse);
        assert_eq!(shown_y(&browse), browse.row_y(&browse.current, SHARED).unwrap());
    }

    #[test]
    fn changing_your_mind_midway_does_not_jump() {
        let (library, mut browse) = start();
        browse.open(&library, 1);
        (0..9).for_each(|_| browse.switch.tick(1.0 / 60.0));
        let (y, [leaving, entering]) = (shown_y(&browse), browse.ghosts());
        browse.open(&library, 0);
        assert!((shown_y(&browse) - y).abs() < 0.01);
        let [now_leaving, now_entering] = browse.ghosts();
        assert!((now_leaving - entering).abs() < 0.001 && (now_entering - leaving).abs() < 0.001);
        finish(&mut browse);
        assert_eq!(browse.current.playlist(), Some(0));
    }

    #[test]
    fn clearing_the_search_returns_to_the_playlist() {
        let (library, mut browse) = start();
        browse.open(&library, 1);
        finish(&mut browse);
        browse.search(&library, "夜".into());
        assert_eq!(*browse.current.songs, [SHARED]);
        assert!(browse.shared(SHARED));
        finish(&mut browse);
        browse.search(&library, "  ".into());
        finish(&mut browse);
        assert_eq!(browse.current.playlist(), Some(1));
    }
}
