//! 播放器知道的一切：歌单、播放状态、封面和歌词。

use crate::{covers::Covers, library::Library, lyrics::Book, player::Player};

/// 音乐从哪来
#[derive(Debug, Clone, PartialEq)]
pub enum Link {
    /// 演示数据
    Demo,
    /// 还没有音乐（本地音乐库在后续阶段接入）
    Idle,
}

pub struct World {
    pub library: Library,
    pub player: Player,
    pub covers: Covers,
    pub book: Book,
    pub link: Link,
}

impl World {
    pub fn demo() -> Self {
        let library = Library::demo();
        let mut player = Player::default();
        player.play(&library, 0, 1);
        Self { library, player, covers: Covers::new(), book: Book::new(false), link: Link::Demo }
    }

    /// 还没有音乐的初始状态
    pub fn idle() -> Self {
        Self { library: Library::default(), player: Player::default(), covers: Covers::new(), book: Book::new(true), link: Link::Idle }
    }

    pub fn tick(&mut self, dt: f32, dragging: bool) {
        // 拖动时停住，等松手再继续
        if !dragging {
            self.player.tick(&self.library, dt);
        }
        self.book.tick(self.player.song(&self.library));
    }

    /// 收藏或取消收藏
    pub fn like(&mut self, song: usize) {
        self.library.songs[song].liked = !self.library.songs[song].liked;
        self.library.version += 1;
    }
}
