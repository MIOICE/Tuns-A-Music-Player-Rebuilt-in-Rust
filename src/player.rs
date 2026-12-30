//! 播放队列和播放状态。
//!
//! 演示模式自己计时推进；网易云模式发出 `AudioOrder` 给内置音频引擎，
//! 并根据引擎汇报的真实进度和播完事件校准与切歌。

use crate::library::{Library, Song};
use std::path::PathBuf;

pub const BARS: usize = 56;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Mode {
    /// 顺序播放，放完停下
    #[default]
    List,
    LoopAll,
    LoopOne,
    Shuffle,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::List, Mode::LoopAll, Mode::LoopOne, Mode::Shuffle];

    pub fn name(self) -> &'static str {
        match self {
            Mode::List => "顺序播放",
            Mode::LoopAll => "列表循环",
            Mode::LoopOne => "单曲循环",
            Mode::Shuffle => "随机播放",
        }
    }

    pub fn following(self) -> Mode {
        Self::ALL[(self as usize + 1) % 4]
    }
}

/// 发给内置音频引擎的指令
#[derive(Debug, Clone, PartialEq)]
pub enum AudioOrder {
    Play { db: i64, local: Option<PathBuf> },
    Pause,
    Resume,
    Seek(f32),
    Stop,
}

/// 队列里的一项
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// 不会重复的编号，时间线靠它认出“同一项换了位置”
    pub id: u64,
    pub song: usize,
    /// 在歌单里的位置（歌单编号、第几首）；全站搜歌来的单曲为 None
    pub place: Option<(String, usize)>,
    /// 手动插进来的，时间线上会岔出分支
    pub inserted: bool,
}

pub struct Player {
    /// 正在放的歌单；全站搜索临时队列为 None
    pub playlist: Option<usize>,
    pub queue: Vec<Item>,
    /// 放到队列里第几首
    pub index: usize,
    pub mode: Mode,
    /// 队列每变一次加一；整条换掉时 `resets` 也加一
    pub stamp: u32,
    pub resets: u32,
    pub position: f32,
    pub playing: bool,
    /// 每根波形柱的高度，0.0 ~ 1.0
    pub waveform: Vec<f32>,
    pub seconds: u32,
    /// 精确时长
    length: f32,
    /// 是否由内置音频引擎真实发声（false = 演示模式）
    pub audio: bool,
    /// 正在缓冲音频
    pub buffering: bool,
    /// 当前播放的是否是 VIP 30 秒试听片段
    pub trial: bool,
    /// 启动恢复的停泊态：界面显示上次的歌但还没真正加载发声，点播放时才发 Play
    parked: bool,
    /// 待转发给音频引擎的操作
    pub orders: Vec<AudioOrder>,
    /// 队列现在是不是打乱的
    mixed: bool,
    next_id: u64,
    seed: u64,
}

impl Default for Player {
    fn default() -> Self {
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |t| t.as_nanos() as u64);
        Self {
            playlist: None,
            queue: Vec::new(),
            index: 0,
            mode: Mode::default(),
            stamp: 0,
            resets: 0,
            position: 0.0,
            playing: false,
            waveform: Vec::new(),
            seconds: 0,
            length: 0.0,
            audio: false,
            buffering: false,
            trial: false,
            parked: false,
            orders: Vec::new(),
            mixed: false,
            next_id: 0,
            seed: seed | 1,
        }
    }
}

impl Player {
    /// 接真实音频引擎的播放器
    pub fn with_audio() -> Self {
        Self { audio: true, ..Default::default() }
    }

    pub fn current(&self) -> Option<usize> {
        self.queue.get(self.index).map(|item| item.song)
    }

    pub fn song<'a>(&self, library: &'a Library) -> Option<&'a Song> {
        library.songs.get(self.current()?)
    }

    fn load(&mut self, library: &Library) {
        self.position = 0.0;
        self.trial = false;
        if let Some(song) = self.song(library) {
            self.seconds = song.seconds;
            self.length = song.seconds as f32;
            self.waveform = made_up_waveform(song.db as u32);
        }
    }

    fn emit(&mut self, order: AudioOrder) {
        if self.audio {
            self.orders.push(order);
        }
    }

    fn item(&mut self, song: usize, place: Option<(String, usize)>, inserted: bool) -> Item {
        self.next_id += 1;
        Item { id: self.next_id, song, place, inserted }
    }

    fn items(&mut self, library: &Library, playlist: usize) -> Vec<Item> {
        let list = &library.playlists[playlist];
        list.songs.iter().enumerate().map(|(i, &song)| self.item(song, Some((list.id.clone(), i)), false)).collect()
    }

    fn replace_queue(&mut self, playlist: Option<usize>, queue: Vec<Item>, index: usize) {
        (self.playlist, self.queue, self.index) = (playlist, queue, index);
        self.stamp += 1;
        self.resets += 1;
        self.mixed = false;
    }

    /// 还没放到的插播歌曲
    fn waiting(&self) -> Vec<Item> {
        self.queue.iter().skip(self.index + 1).filter(|item| item.inserted).cloned().collect()
    }

    /// 播放某个歌单里的第几首
    pub fn play(&mut self, library: &Library, playlist: usize, index: usize) {
        let Some(list) = library.playlists.get(playlist).filter(|list| index < list.songs.len()) else { return };
        let place = Some((list.id.clone(), index));
        // 还是同一个歌单：队列不动，直接跳过去，插播的歌也都还在
        if self.playlist == Some(playlist)
            && let Some(at) = self.queue.iter().position(|item| !item.inserted && item.place == place)
        {
            return self.jump(library, at);
        }
        let waiting = self.waiting();
        let mut queue = self.items(library, playlist);
        let mut at = index;
        let mixed = self.mode == Mode::Shuffle;
        if mixed {
            queue.swap(0, index);
            self.shuffle(&mut queue[1..]);
            at = 0;
        }
        queue.splice(at + 1..at + 1, waiting);
        self.replace_queue(Some(playlist), queue, at);
        self.mixed = mixed;
        self.start(library);
    }

    /// 播放一组临时列表（如网易云全站搜索结果）里的第几首
    pub fn play_songs(&mut self, library: &Library, songs: &[usize], index: usize) {
        if index >= songs.len() {
            return;
        }
        let waiting = self.waiting();
        let mut queue: Vec<Item> = songs.iter().map(|&song| self.item(song, None, false)).collect();
        let mut at = index;
        let mixed = self.mode == Mode::Shuffle;
        if mixed {
            queue.swap(0, index);
            self.shuffle(&mut queue[1..]);
            at = 0;
        }
        queue.splice(at + 1..at + 1, waiting);
        self.replace_queue(None, queue, at);
        self.mixed = mixed;
        self.start(library);
    }

    /// 跳到队列里的第几首
    pub fn jump(&mut self, library: &Library, mut at: usize) {
        if at >= self.queue.len() {
            return;
        }
        // 随机播放时，把选中的歌提到前面，免得中间的歌全被跳过
        if self.mode == Mode::Shuffle && at > self.index + 1 {
            let item = self.queue.remove(at);
            at = self.index + 1;
            self.queue.insert(at, item);
            self.stamp += 1;
        }
        self.index = at;
        self.start(library);
    }

    /// 从头播放 `index` 指着的歌
    fn start(&mut self, library: &Library) {
        self.playing = true;
        self.parked = false;
        self.mix();
        self.load(library);
        if let Some(song) = self.song(library) {
            let db = song.db;
            let local = song.local_path.clone();
            if self.audio {
                self.buffering = true;
            }
            self.emit(AudioOrder::Play { db, local });
        }
    }

    /// 重启恢复上次听的歌单与歌曲：停在暂停态不自动出声，点播放才加载
    pub fn park(&mut self, library: &Library, playlist: usize, index: usize) {
        let Some(list) = library.playlists.get(playlist).filter(|list| index < list.songs.len()) else { return };
        let _ = list;
        let queue = self.items(library, playlist);
        self.replace_queue(Some(playlist), queue, index);
        self.playing = false;
        self.buffering = false;
        self.parked = true;
        self.load(library);
    }

    /// 随机模式下，如果队列还没打乱过，现在打乱：正在放的排第一，插播的紧随其后
    fn mix(&mut self) {
        if self.mode != Mode::Shuffle || self.mixed || self.queue.is_empty() {
            return;
        }
        let waiting = self.waiting();
        let now = self.queue.remove(self.index);
        let mut rest: Vec<Item> = self.queue.drain(..).filter(|item| !item.inserted).collect();
        self.shuffle(&mut rest);
        self.queue = std::iter::once(now).chain(waiting).chain(rest).collect();
        self.index = 0;
        self.mixed = true;
        self.stamp += 1;
    }

    /// 插到下一首
    pub fn play_next(&mut self, library: &Library, song: usize) {
        self.insert(library, song, self.index + 1);
    }

    /// 加到队尾
    pub fn play_later(&mut self, library: &Library, song: usize) {
        self.insert(library, song, self.queue.len());
    }

    fn insert(&mut self, library: &Library, song: usize, at: usize) {
        if song >= library.songs.len() {
            return;
        }
        let place = library.locate(song).map(|(id, index)| (id.to_string(), index));
        if self.queue.is_empty() {
            if let Some((id, index)) = place
                && let Some(playlist) = library.find(&id)
            {
                self.play(library, playlist, index);
            } else {
                self.play_songs(library, &[song], 0);
            }
            return;
        }
        let item = self.item(song, place, true);
        self.queue.insert(at.min(self.queue.len()), item);
        self.stamp += 1;
    }

    /// 从队列里拿掉；正在放的不能拿
    pub fn remove(&mut self, at: usize) {
        if at == self.index || at >= self.queue.len() {
            return;
        }
        self.queue.remove(at);
        if at < self.index {
            self.index -= 1;
        }
        self.stamp += 1;
    }

    pub fn set_mode(&mut self, mode: Mode) {
        let was = std::mem::replace(&mut self.mode, mode);
        if self.queue.is_empty() || (was == Mode::Shuffle) == (mode == Mode::Shuffle) {
            return;
        }
        let waiting = self.waiting();
        if mode == Mode::Shuffle {
            // 听过的不动，插播的仍排最前，其余打乱
            let rest = self.queue.split_off(self.index + 1);
            let mut rest: Vec<Item> = rest.into_iter().filter(|item| !item.inserted).collect();
            self.shuffle(&mut rest);
            self.queue.extend(waiting);
            self.queue.extend(rest);
            self.mixed = true;
        } else {
            // 恢复歌单原来的顺序，从正在放的歌（或它之前的那首）接着走
            let now = self.queue[self.index].clone();
            let anchor = self.queue[..=self.index].iter().rev().find(|item| !item.inserted).map(|item| item.id);
            let mut queue: Vec<Item> = self.queue.iter().filter(|item| !item.inserted).cloned().collect();
            queue.sort_by_key(|item| item.place.as_ref().map(|(_, index)| *index));
            let mut at = queue.iter().position(|item| Some(item.id) == anchor).map_or(0, |at| at + 1);
            if now.inserted {
                queue.insert(at, now);
                at += 1;
            }
            self.index = at.saturating_sub(1);
            queue.splice(at..at, waiting);
            self.queue = queue;
            self.mixed = false;
        }
        self.stamp += 1;
    }

    fn shuffle(&mut self, items: &mut [Item]) {
        for i in (1..items.len()).rev() {
            // xorshift：简单的伪随机数，用来洗牌足够了
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            items.swap(i, (self.seed % (i as u64 + 1)) as usize);
        }
    }

    /// 这一首自然放完后，接着放队列里第几首
    pub fn upcoming(&self) -> Option<usize> {
        match self.mode {
            _ if self.queue.is_empty() => None,
            Mode::LoopOne => Some(self.index),
            _ if self.index + 1 < self.queue.len() => Some(self.index + 1),
            Mode::List => None,
            _ => self.queue.iter().position(|item| !item.inserted).or(Some(0)),
        }
    }

    /// 下一首将播放的网易云歌曲编号（本地文件秒开无需预取）
    pub fn next_db(&self, library: &Library) -> Option<i64> {
        let at = self.upcoming()?;
        if at == self.index {
            return None;
        }
        let song = self.queue.get(at)?.song;
        library.songs.get(song).filter(|s| s.local_path.is_none()).map(|s| s.db)
    }

    pub fn next(&mut self, library: &Library) {
        if self.index + 1 < self.queue.len() {
            // 按队列顺序走，不用 `jump`：那是给“挑一首歌”用的
            self.index += 1;
            self.start(library);
        } else {
            self.wrap(library);
        }
    }

    /// 刚开头时回到上一首，否则回到本首开头（和常见播放器一致）
    pub fn previous(&mut self, library: &Library) {
        if self.position > 3.0 {
            self.seek(0.0);
        } else if !self.queue.is_empty() {
            self.index = self.index.checked_sub(1).unwrap_or(self.queue.len() - 1);
            self.start(library);
        }
    }

    /// 从头再来一轮。插播的只放一次；随机播放重新洗牌
    fn wrap(&mut self, library: &Library) {
        if self.queue.iter().any(|item| !item.inserted) {
            self.queue.retain(|item| !item.inserted);
        }
        if self.queue.is_empty() {
            return;
        }
        if self.mode == Mode::Shuffle {
            let mut queue = std::mem::take(&mut self.queue);
            self.shuffle(&mut queue);
            self.queue = queue;
            self.mixed = true;
        }
        self.index = 0;
        self.stamp += 1;
        self.start(library);
    }

    /// 一首放完了
    fn finish(&mut self, library: &Library) {
        if self.mode == Mode::LoopOne {
            if self.audio {
                // 音频流已结束，重播当前曲目（直接命中本地缓存）
                self.start(library);
            } else {
                self.position = 0.0;
            }
        } else if self.upcoming().is_some() {
            self.next(library);
        } else {
            self.playing = false;
            self.buffering = false;
            self.position = self.length;
            self.emit(AudioOrder::Stop);
        }
    }

    pub fn toggle(&mut self, library: &Library) {
        if self.queue.is_empty() {
            return;
        }
        if self.parked {
            self.start(library);
            return;
        }
        self.playing = !self.playing;
        self.emit(if self.playing { AudioOrder::Resume } else { AudioOrder::Pause });
    }

    /// 拖动时调用：只移动画面，松手后再用 `settle` 真正跳转
    pub fn scrub(&mut self, progress: f32) {
        self.position = progress.clamp(0.0, 1.0) * self.seconds as f32;
    }

    pub fn settle(&mut self) {
        self.emit(AudioOrder::Seek(self.position));
    }

    pub fn seek(&mut self, seconds: f32) {
        self.position = seconds.clamp(0.0, self.seconds as f32);
        self.settle();
    }

    pub fn skip(&mut self, seconds: f32) {
        self.seek(self.position + seconds);
    }

    /// 音频引擎开始出声时更新精确时长与试听状态
    pub fn on_started(&mut self, duration: Option<f32>, trial: bool) {
        self.buffering = false;
        self.trial = trial;
        if let Some(d) = duration.filter(|&d| d > 0.5) {
            self.length = d;
            self.seconds = d.round() as u32;
        }
    }

    /// 用音频引擎的真实播放进度平滑校准
    pub fn on_progress(&mut self, position: f32, playing: bool) {
        self.buffering = false;
        self.playing = playing;
        let clamped = if self.length > 0.0 { position.clamp(0.0, self.length) } else { position.max(0.0) };
        let gap = clamped - self.position;
        self.position += if gap.abs() > 0.6 { gap } else { gap * 0.35 };
    }

    /// 音频引擎回报当前曲目已播完
    pub fn on_ended(&mut self, library: &Library) {
        self.buffering = false;
        self.finish(library);
    }

    /// 收到后台算好的真实波形时替换占位波形
    pub fn set_waveform(&mut self, library: &Library, db: i64, bars: Vec<f32>) {
        if self.song(library).is_some_and(|s| s.db == db) && bars.len() == BARS {
            self.waveform = bars;
        }
    }

    /// 时间前进 dt 秒
    pub fn tick(&mut self, library: &Library, dt: f32) {
        if !self.playing || self.queue.is_empty() || self.buffering {
            return;
        }
        self.position += dt;
        if self.audio {
            if self.length > 0.0 {
                self.position = self.position.min(self.length);
            }
        } else if self.length - self.position <= 0.0 {
            self.finish(library);
        }
    }

    pub fn progress(&self) -> f32 {
        if self.seconds == 0 { 0.0 } else { (self.position / self.seconds as f32).clamp(0.0, 1.0) }
    }

    pub fn elapsed(&self) -> String {
        clock(self.position as u32)
    }

    /// 总时长减去已显示的秒数，这样两个时间相加总等于总时长
    pub fn remaining(&self) -> String {
        clock(self.seconds.saturating_sub(self.position as u32))
    }
}

pub fn clock(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// 占位波形，收到后台算好的真实波形后会立刻替换
fn made_up_waveform(seed: u32) -> Vec<f32> {
    let seed = seed.wrapping_mul(2654435761) >> 16;
    let shift = (seed % 7) as f32 * 0.02 - 0.06;
    let phase = (seed % 97) as f32 * 0.37;
    let bar = |i: usize| {
        let x = i as f32 / BARS as f32;
        let section = match x + shift {
            x if x < 0.10 => 0.30,
            x if x < 0.32 => 0.55,
            x if x < 0.50 => 0.92,
            x if x < 0.62 => 0.50,
            x if x < 0.70 => 0.32,
            x if x < 0.90 => 1.00,
            _ => 0.35,
        };
        let wobble = (i as f32 * 1.7 + phase).sin() * 0.5 + (i as f32 * 0.63 + 1.0 + phase).sin() * 0.5;
        (section * (0.78 + 0.22 * wobble)).clamp(0.08, 1.0)
    };
    (0..BARS).map(bar).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> (Library, Player) {
        let library = Library::demo();
        let mut player = Player::default();
        player.play(&library, 0, 1);
        (library, player)
    }

    fn titles<'a>(library: &'a Library, player: &Player, range: std::ops::Range<usize>) -> Vec<&'a str> {
        player.queue[range].iter().map(|item| library.songs[item.song].title.as_str()).collect()
    }

    #[test]
    fn play_next_turns_a_c_into_a_b_c() {
        let (library, mut player) = demo();
        assert_eq!(titles(&library, &player, 1..3), ["灯塔来信", "正午的风"]);
        player.play_next(&library, 12);
        assert_eq!(titles(&library, &player, 1..4), ["灯塔来信", "编译中", "正午的风"]);
        assert!(player.queue[2].inserted);
        // 后选的排在最前面，确实是“下一首”
        player.play_next(&library, 14);
        assert_eq!(titles(&library, &player, 1..5), ["灯塔来信", "白噪音", "编译中", "正午的风"]);
        player.next(&library);
        assert_eq!(player.song(&library).unwrap().title, "白噪音");
        player.remove(3);
        assert_eq!(titles(&library, &player, 1..4), ["灯塔来信", "白噪音", "正午的风"]);
        player.remove(player.index); // 正在放的拿不掉
        assert_eq!(player.song(&library).unwrap().title, "白噪音");
    }

    #[test]
    fn picking_another_song_keeps_what_was_inserted() {
        let (library, mut player) = demo();
        player.play_next(&library, 12);
        player.play(&library, 0, 0);
        assert_eq!(titles(&library, &player, 0..3), ["远山", "灯塔来信", "编译中"]);
        player.play(&library, 2, 1);
        assert_eq!(titles(&library, &player, 1..4), ["月光邮局", "编译中", "守灯人"]);
    }

    #[test]
    fn each_mode_ends_a_song_its_own_way() {
        let last = |mode: Mode| {
            let (library, mut player) = demo();
            player.set_mode(mode);
            player.index = player.queue.len() - 1;
            player.start(&library);
            player.tick(&library, 9999.0);
            (player.index, player.playing)
        };
        assert_eq!(last(Mode::List), (11, false));
        assert_eq!(last(Mode::LoopAll), (0, true));
        assert_eq!(last(Mode::LoopOne), (11, true));
        assert_eq!(last(Mode::Shuffle), (0, true));
    }

    #[test]
    fn inserted_songs_play_only_once() {
        let (library, mut player) = demo();
        player.set_mode(Mode::LoopAll);
        player.play_later(&library, 12);
        assert_eq!(player.queue.len(), 13);
        player.index = 12;
        player.next(&library);
        assert_eq!((player.index, player.queue.len()), (0, 12));
    }

    #[test]
    fn shuffle_keeps_every_song_and_can_be_undone() {
        let (library, mut player) = demo();
        let original: Vec<usize> = player.queue.iter().map(|item| item.song).collect();
        player.play_next(&library, 12);
        player.set_mode(Mode::Shuffle);
        assert_eq!(player.song(&library).unwrap().title, "灯塔来信");
        assert_eq!(library.songs[player.queue[2].song].title, "编译中"); // 插播的仍是下一首
        let mut shuffled: Vec<usize> = player.queue.iter().filter(|item| !item.inserted).map(|item| item.song).collect();
        assert_ne!(shuffled, original);
        shuffled.sort();
        assert_eq!(shuffled, original);
        player.set_mode(Mode::List);
        assert_eq!(titles(&library, &player, 0..4), ["远山", "灯塔来信", "编译中", "正午的风"]);
        assert_eq!(player.index, 1);
    }

    #[test]
    fn seeking_stays_inside_the_song() {
        let (_, mut player) = demo();
        player.scrub(1.7);
        assert_eq!(player.position, 225.0);
        player.skip(-9999.0);
        assert_eq!(player.position, 0.0);
    }

    #[test]
    fn previous_goes_back_or_restarts() {
        let (library, mut player) = demo();
        player.position = 30.0;
        player.previous(&library);
        assert_eq!((player.index, player.position), (1, 0.0));
        player.previous(&library);
        player.previous(&library);
        assert_eq!(player.index, 11);
    }

    #[test]
    fn pausing_freezes_time() {
        let (library, mut player) = demo();
        player.tick(&library, 65.5);
        player.toggle(&library);
        player.tick(&library, 10.0);
        assert_eq!((player.elapsed().as_str(), player.remaining().as_str()), ("1:05", "2:40"));
    }

    #[test]
    fn nothing_playing_is_harmless() {
        let library = Library::default();
        let mut player = Player::default();
        player.toggle(&library);
        player.next(&library);
        player.previous(&library);
        player.set_mode(Mode::Shuffle);
        player.remove(0);
        player.jump(&library, 3);
        player.tick(&library, 1.0);
        assert!(player.song(&library).is_none());
        assert_eq!(player.progress(), 0.0);
    }

    #[test]
    fn audio_mode_emits_orders_and_advances_on_ended() {
        let library = Library::demo();
        let mut player = Player::with_audio();
        player.play(&library, 0, 1);
        assert!(player.buffering);
        assert_eq!(player.orders, [AudioOrder::Play { db: 2, local: None }]);
        player.orders.clear();

        // 引擎还没开始出声时，tick 不提前切歌
        player.tick(&library, 999.0);
        assert_eq!(player.index, 1);

        player.on_started(Some(30.0), true);
        assert!(!player.buffering && player.trial && player.seconds == 30);
        assert_eq!(player.next_db(&library), Some(3));

        player.on_ended(&library);
        assert_eq!(player.index, 2);
        assert_eq!(player.orders, [AudioOrder::Play { db: 3, local: None }]);

        // 单曲循环在真实音频模式下重新播放同一首
        player.orders.clear();
        player.set_mode(Mode::LoopOne);
        player.on_ended(&library);
        assert_eq!(player.index, 2);
        assert_eq!(player.orders, [AudioOrder::Play { db: 3, local: None }]);

        // 启动恢复停泊态：不立即出声，点播放才发出 Play
        player.orders.clear();
        player.park(&library, 0, 4);
        assert!(!player.playing && player.orders.is_empty());
        player.toggle(&library);
        assert!(player.playing);
        assert_eq!(player.orders, [AudioOrder::Play { db: 5, local: None }]);
    }
}
