//! 把“播放到哪了、在哪一页、什么风格”变成“画面长什么样”。窗口和截图共用这一份。

use crate::{
    browse::Browse,
    controls::Controls,
    covers::HAZE,
    digits::{self, Digits},
    geometry::{self, Geometry},
    graph::Graph,
    mood::{MOODS, Params},
    motion::Spring,
    overlay::Overlay,
    player::Player,
    timeline::{self, Head, Look},
    world::World,
};
use std::f32::consts::PI;

pub struct View {
    /// 当前显示的场景参数，会逐渐靠近 `target`
    pub params: Params,
    target: Params,
    /// 用户用数字键指定的氛围；换歌后恢复为跟随封面
    chosen: Option<usize>,
    haze: Vec<[f32; 3]>,
    haze_target: Vec<[f32; 3]>,
    /// 0 = 像素风，1 = 磨砂风
    pub style: Spring,
    /// 0 = 歌单页，1 = 正在播放页
    pub expand: Spring,
    /// 0 = 不显示歌词，1 = 显示
    pub words: Spring,
    /// 歌词滚动到第几句，以及这一句出现了多久
    pub verse: Spring,
    pub verse_age: f32,
    /// 正在看哪个歌单
    pub browse: Browse,
    pub graph: Graph,
    pub controls: Controls,
    /// 换歌时，封面从上一张过渡到这一张
    pub cover: Spring,
    pub last_song: Option<usize>,
    pub wave: Overlay,
    pub time_left: Overlay,
    /// 按了 Ctrl+F，下一帧把光标放进搜索框
    pub find: bool,
    pub hover: Option<f32>,
    pub dragging: bool,
    pub maximized: bool,
    pub progress: f32,
    pub grip: f32,
    digits: Digits,
    song: Option<usize>,
    settling: bool,
}

impl View {
    pub fn new() -> Self {
        let size = (HAZE[0] * HAZE[1]) as usize;
        let [r, g, b, _] = MOODS[0].params.palette[3];
        Self {
            params: MOODS[0].params,
            target: MOODS[0].params,
            chosen: None,
            haze: vec![[r, g, b]; size],
            haze_target: vec![[r, g, b]; size],
            style: Spring::new(0.0, 6.0),
            expand: Spring::new(0.0, 7.5),
            words: Spring::new(0.0, 7.0),
            verse: Spring::new(0.0, 7.0),
            verse_age: 9.0,
            browse: Browse::new(),
            graph: Graph::new(),
            controls: Controls::new(),
            cover: Spring::new(1.0, 8.0),
            last_song: None,
            wave: geometry::wave_overlay(),
            time_left: Overlay::new(digits::SIZE),
            find: false,
            hover: None,
            dragging: false,
            maximized: false,
            progress: 0.0,
            grip: 0.0,
            digits: Digits::default(),
            song: None,
            settling: false,
        }
    }

    pub fn expanded(&self) -> bool {
        self.expand.target > 0.5
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        self.expand.target = expanded as u8 as f32;
    }

    pub fn frosted(&self) -> bool {
        self.style.target > 0.5
    }

    pub fn set_frosted(&mut self, frosted: bool) {
        self.style.target = frosted as u8 as f32;
    }

    /// 打开程序时直接就是上次的风格，不播放切换动画
    pub fn start_frosted(&mut self, frosted: bool) {
        self.set_frosted(frosted);
        self.style.value = self.style.target;
    }

    pub fn choose_mood(&mut self, mood: usize) {
        self.chosen = Some(mood);
    }

    /// 上一个 / 下一个氛围
    pub fn turn_mood(&mut self, by: usize, world: &World) {
        let cover = world.player.current().and_then(|song| world.covers.song(&world.library, song));
        let now = self.chosen.or(cover.map(|c| c.look.mood)).unwrap_or(0);
        self.chosen = Some((now + by) % MOODS.len());
    }

    /// 推进动画。之后再用 `expand` 算布局、调用 `paint`
    pub fn tick(&mut self, world: &World, dt: f32) {
        let player = &world.player;
        if self.song != player.current() {
            self.last_song = self.song;
            self.song = player.current();
            self.chosen = None;
            (self.cover.value, self.cover.target) = (0.0, 1.0);
        }
        // 配色和场景都来自封面；封面还没读好时，先保持原样
        if let Some(cover) = self.song.and_then(|song| world.covers.song(&world.library, song)) {
            let look = &cover.look;
            self.target = MOODS[look.mood].params;
            (self.target.palette, self.target.panel, self.target.ink) = (look.palette, look.panel, look.ink);
            self.haze_target.clone_from(&cover.haze);
        }
        if let Some(mood) = self.chosen {
            self.target = MOODS[mood].params;
        }

        // 每秒靠近固定比例，帧率变化时手感不变
        let follow = |speed: f32| 1.0 - (-dt * speed).exp();
        self.params.time += dt;
        self.params.approach(&self.target, follow(4.0));
        let amount = follow(3.5);
        for (now, goal) in self.haze.iter_mut().zip(&self.haze_target) {
            (0..3).for_each(|i| now[i] += (goal[i] - now[i]) * amount);
        }
        // 拖动时紧跟鼠标；换歌时让太阳慢一点滑回起点
        let gap = (player.progress() - self.progress).abs();
        let speed = if self.dragging || gap < 0.05 { 16.0 } else { 7.0 };
        self.progress += (player.progress() - self.progress) * follow(speed);
        self.grip += (self.dragging as u8 as f32 - self.grip) * follow(18.0);
        let haze_gap = self.haze[0].iter().zip(self.haze_target[0]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        self.settling = (player.progress() - self.progress).abs() > 0.004
            || (self.dragging as u8 as f32 - self.grip).abs() > 0.02
            || haze_gap > 0.004
            || !self.params.settled(&self.target);

        self.words.target = world.book.enabled as u8 as f32;
        self.words.tick(dt);
        let verse = world.book.lyrics.place(player.position, player.progress());
        self.verse_age = (self.verse_age + dt).min(9.0);
        if verse != self.verse.target {
            if verse.floor() != self.verse.target.floor() {
                self.verse_age = 0.0;
            }
            self.verse.target = verse;
        }
        self.verse.tick(dt);
        self.browse.refresh(&world.library);

        self.style.tick(dt);
        self.expand.tick(dt);
        self.cover.tick(dt);
        self.browse.switch.tick(dt);
        self.controls.tick(dt, player.playing, player.mode);
        self.graph.tick(player, dt);
        self.digits.show(&player.remaining());
        self.digits.tick(dt);
    }

    pub fn paint(&mut self, player: &Player, geometry: &Geometry) {
        self.params.sun = sun_at(self.progress, geometry.sky_span(), self.expand.value);

        self.time_left.clear();
        self.digits.draw(&mut self.time_left);

        self.wave.clear();
        let head = match &self.target {
            p if p.rain > 0.5 => Head::Drop,
            p if p.moon > 0.5 => Head::Moon,
            _ => Head::Sun,
        };
        let label = self.label_shown(player);
        timeline::draw(&mut self.wave, player, &Look {
            head,
            progress: self.progress,
            hover: if self.dragging { None } else { self.hover },
            grip: self.grip,
            label,
        });
    }

    /// 播放头上的时间，暂停时闪烁
    pub fn label_shown(&self, player: &Player) -> bool {
        player.playing || self.dragging || self.params.time.fract() < 0.6
    }

    pub fn haze_bytes(&self) -> Vec<u8> {
        self.haze.iter().flat_map(|&[r, g, b]| [r, g, b, 1.0].map(|c| (c * 255.0) as u8)).collect()
    }

    /// 雨丝比场景里其他东西动得快
    pub fn raining(&self) -> bool {
        self.params.rain > 0.02 && self.style.value < 1.0
    }

    /// 有快速动画时需要更高帧率
    pub fn busy(&self) -> bool {
        let singing = self.expand.value > 0.5 && self.words.value > 0.0 && (self.verse.moving() || self.verse_age < 0.8);
        let springs = [&self.words, &self.style, &self.expand, &self.cover];
        self.dragging
            || self.settling
            || singing
            || self.browse.switching()
            || (self.expand.value > 0.25 && self.graph.moving())
            || self.controls.moving()
            || springs.iter().any(|spring| spring.moving())
            || (self.expand.value > 0.5 && self.style.value < 1.0 && self.digits.moving())
    }
}

/// 太阳的轨迹：开头从左侧升起，中段最高，结尾在右侧落下。
/// 横幅比较矮，弧线也压低一些，保证太阳一直看得见
fn sun_at(progress: f32, [left, right]: [f32; 2], expand: f32) -> [f32; 2] {
    let height = 55.0 + 61.0 * expand;
    [left + 40.0 + progress * (right - left - 80.0), 170.0 - height * (progress * PI).sin()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sun_rises_then_sets_inside_the_picture() {
        for expand in [0.0, 1.0] {
            let [start, middle, end] = [0.0, 0.5, 1.0].map(|p| sun_at(p, [-50.0, 380.0], expand));
            assert!(-50.0 < start[0] && start[0] < middle[0] && middle[0] < end[0] && end[0] < 380.0);
            assert!(middle[1] < start[1] - 50.0 && (start[1] - end[1]).abs() < 0.01);
        }
    }

    #[test]
    fn colors_follow_the_song_until_the_user_picks_a_mood() {
        let mut world = World::demo();
        let mut view = View::new();
        view.tick(&world, 0.016);
        let look = world.covers.song(&world.library, world.player.current().unwrap()).unwrap().look.clone();
        assert_eq!(view.target.palette, look.palette);
        view.choose_mood(4);
        view.tick(&world, 0.016);
        assert_eq!(view.target.palette, MOODS[4].params.palette);
        world.player.next(&world.library);
        view.tick(&world, 0.016);
        assert_eq!(view.chosen, None);
    }

    #[test]
    fn everything_comes_to_rest() {
        let mut world = World::demo();
        world.player.toggle(&world.library);
        let mut view = View::new();
        (0..400).for_each(|_| view.tick(&world, 0.016));
        assert!(!view.busy());
    }
}
