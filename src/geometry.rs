//! 窗口里每一块放在哪。画面、文字和鼠标都从这里取位置，不会各算各的。
//!
//! 单位都是物理像素；`k` 是展开程度：0 = 歌单页，1 = 正在播放页。

use crate::{digits, overlay::Overlay, timeline};

/// 场景画布大小，与 common.wgsl 里的 CANVAS 一致
pub const CANVAS: [u32; 2] = [640, 400];
/// 场景坐标原点在画布里的位置，与 common.wgsl 里的 ORIGIN 一致
pub const ORIGIN: [f32; 2] = [130.0, 80.0];

const GAP: f32 = 12.0;
pub const TOP: f32 = 34.0;
pub const WIN_BTN: f32 = 42.0;
const BAR: f32 = 84.0;
const SIDEBAR: [f32; 2] = [204.0, 262.0]; // 歌单页 / 正在播放页的侧栏宽度
pub const BANNER: f32 = 256.0;
const DISSOLVE: f32 = 36.0; // 溶解带的高度（画布像素），与 composite.wgsl 一致

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    /// 换算成 egui 用的逻辑坐标
    pub fn points(self, dpi: f32) -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(self.x, self.y) / dpi, egui::vec2(self.w, self.h) / dpi)
    }
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub window: [f32; 2],
    pub dpi: f32,
    pub panel: Area,
    pub bar: Area,
    /// 场景里一个像素占几个屏幕像素。整数，且过渡中不变，像素才不会抖
    pub scale: f32,
    /// 面板左上角对应画布的哪个像素
    pub crop: [f32; 2],
    /// 场景在面板里显示到第几行（画布像素），之后溶解成面板底色
    pub edge: f32,
    pub wave: Area,
    pub wave_scale: f32,
    pub digits: Area,
}

fn mix(a: f32, b: f32, k: f32) -> f32 {
    a + (b - a) * k
}

impl Geometry {
    pub fn new(width: u32, height: u32, dpi: f32, k: f32) -> Self {
        let (w, h) = (width as f32, height as f32);
        let gap = GAP * dpi;
        let bar = Area { x: gap, y: h - gap - BAR * dpi, w: w - gap * 2.0, h: BAR * dpi };

        let left = (mix(SIDEBAR[0], SIDEBAR[1], k) * dpi).round();
        let top = TOP * dpi;
        let panel = Area { x: left, y: top, w: w - gap - left, h: bar.y - gap - top };

        // 放大到刚好能铺满整个面板
        let widest = w - gap - SIDEBAR[0] * dpi;
        let scale = (widest / CANVAS[0] as f32).max(panel.h / CANVAS[1] as f32).ceil().max(1.0);
        let (art_w, art_h) = (panel.w / scale, panel.h / scale);
        let crop_x = (286.0 - art_w * 0.5).clamp(0.0, CANVAS[0] as f32 - art_w);
        // 歌单页的横幅对准山和湖面；展开后底边对准草丛，露出更多天空
        let banner = BANNER * dpi / scale;
        let crop_y = mix(ORIGIN[1] + 214.0 - banner, ORIGIN[1] + 276.0 - art_h, k);
        let edge = mix(banner, art_h + DISSOLVE + 2.0, k);
        // 只要看得见的部分不超出画布就行，溶解掉的部分不算
        let crop_y = crop_y.clamp(0.0, (CANVAS[1] as f32 - art_h.min(edge)).max(0.0));

        let wave_scale = (2.0 * dpi).round().max(1.0);
        let wave_w = timeline::SIZE[0] as f32 * wave_scale;
        let (from, to) = (bar.x + 452.0 * dpi, bar.x + bar.w - 132.0 * dpi);
        let wave = Area {
            x: (from + (to - from - wave_w) * 0.5).max(from).round(),
            y: bar.y.round(),
            w: wave_w,
            h: timeline::SIZE[1] as f32 * wave_scale,
        };

        let [dw, dh] = digits::SIZE.map(|n| n as f32 * scale);
        let digits = Area { x: panel.x + panel.w - dw - 8.0 * scale, y: panel.y + 6.0 * scale, w: dw, h: dh };

        Self {
            window: [w, h],
            dpi,
            panel,
            bar,
            scale,
            crop: [crop_x.round(), crop_y.round()],
            edge,
            wave,
            wave_scale,
            digits,
        }
    }

    /// 正在播放的封面：从播放条里的小图，长成播放页里的大图。
    /// 像素风停在左上角，磨砂风停在正中。返回逻辑坐标和圆角
    pub fn hero(&self, k: f32, style: f32, words: f32, swell: f32) -> (egui::Rect, f32) {
        let home = self.thumb();
        let page = self.panel.points(self.dpi);
        let corner = egui::Rect::from_min_size(page.min + egui::vec2(24.0, 22.0), egui::Vec2::splat(96.0));
        // 磨砂风显示歌词时，封面缩小并让到左边
        let alone = (page.height() - 170.0).min(page.width() - 120.0).clamp(120.0, 460.0);
        let beside = (page.height() - 190.0).min(page.width() * 0.38).clamp(120.0, 380.0);
        let x = mix(page.center().x, page.left() + 40.0 + beside * 0.5, words);
        let middle = egui::pos2(x, page.center().y + 38.0);
        let center = egui::Rect::from_center_size(middle, egui::Vec2::splat(mix(alone, beside, words) * swell));
        let goal = corner.lerp_towards(&center, style);
        (home.lerp_towards(&goal, k), mix(mix(7.0, 16.0, k), 0.0, 1.0 - style))
    }

    /// 磨砂风的歌词栏
    pub fn verses(&self) -> egui::Rect {
        let (cover, _) = self.hero(1.0, 1.0, 1.0, 1.0);
        let page = self.panel.points(self.dpi);
        egui::Rect::from_min_max(egui::pos2(cover.right() + 48.0, page.top() + 96.0), page.max - egui::vec2(36.0, 24.0))
    }

    /// 播放条里的小封面
    pub fn thumb(&self) -> egui::Rect {
        let bar = self.bar.points(self.dpi);
        egui::Rect::from_center_size(egui::pos2(bar.left() + 42.0, bar.center().y), egui::Vec2::splat(52.0))
    }

    /// 场景里看得见的左右边界（场景坐标），太阳在这之间移动
    pub fn sky_span(&self) -> [f32; 2] {
        let left = self.crop[0] - ORIGIN[0];
        [left, left + self.panel.w / self.scale]
    }

    /// 窗口坐标 → 波形条自己的像素坐标
    pub fn to_wave(self, x: f32, y: f32) -> (f32, f32) {
        ((x - self.wave.x) / self.wave_scale, (y - self.wave.y) / self.wave_scale)
    }

    /// 传给合成着色器的数据，顺序与 composite.wgsl 里的 Frame 一致
    pub fn uniform(&self, k: f32, [leaving, entering]: [f32; 2], style: f32, words: f32) -> [[f32; 4]; 9] {
        let home = |k: f32| (mix(SIDEBAR[0], SIDEBAR[1], k) * self.dpi).round();
        let area = |a: Area| [a.x, a.y, a.w, a.h];
        // 旧文字先退场，新文字再进场，中间略有重叠
        let leave = (k / 0.75).clamp(0.0, 1.0);
        let enter = ((1.0 - k) / 0.75).clamp(0.0, 1.0);
        [
            [self.window[0], self.window[1], self.dpi, k],
            area(self.panel),
            area(self.bar),
            [self.scale, self.crop[0], self.crop[1], self.edge],
            [self.wave.x, self.wave.y, self.wave_scale, 0.0],
            [self.digits.x, self.digits.y, self.scale, ((k - 0.45) / 0.5).clamp(0.0, 1.0)],
            [leave, enter, leaving.max(leave), entering.max(leave)],
            [home(0.0), home(1.0), 0.0, 0.0],
            // 弹簧收尾很慢，掐掉两头，免得最后几个点阵迟迟不翻过去
            [((style - 0.03) / 0.94).clamp(0.0, 1.0), BANNER, enter.max(1.0 - words), 0.0],
        ]
    }
}

pub fn wave_overlay() -> Overlay {
    Overlay::new(timeline::SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 各种窗口大小、过渡的每个阶段，场景都必须盖满面板，各块也不能重叠
    #[test]
    fn layout_holds_at_every_size_and_stage() {
        for (w, h, dpi) in [(1160, 640, 1.0), (1180, 760, 1.0), (2360, 1520, 2.0), (3840, 2100, 2.0), (1160, 1300, 1.0)] {
            for step in 0..=10 {
                let k = step as f32 / 10.0;
                let g = Geometry::new(w, h, dpi, k);
                let what = format!("{w}x{h} k={k}");
                assert!(g.crop[0] + g.panel.w / g.scale <= CANVAS[0] as f32 + 1.0, "{what}");
                let shown = (g.panel.h / g.scale).min(g.edge);
                assert!(g.crop[1] + shown <= CANVAS[1] as f32 + 1.0, "{what}");
                assert!(g.panel.y + g.panel.h < g.bar.y, "{what}");
                assert!(g.wave.x + g.wave.w <= g.bar.x + g.bar.w - 90.0 * dpi, "{what}");
            }
        }
    }
}
