//! 几层文字，各画到一张和窗口一样大的透明图上，再交给合成着色器。
//! 分开画，每一层才能各自模糊和淡出。

use crate::{geometry::Geometry, lyrics::Lyrics, ui::{self, Action, Scene, Theme}, view::View, world::{Link, World}};
use egui::{CursorIcon, Event, FullOutput, RawInput};
use egui_wgpu::{RendererOptions, ScreenDescriptor};
use wgpu::*;

pub const COUNT: usize = 7;
pub const PIXEL_WORDS: usize = 5;
pub const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;

pub struct Layer {
    pub ctx: egui::Context,
    renderer: egui_wgpu::Renderer,
    /// 字体延迟到该层首次真正绘制时再安装，避免启动时重复解析多份中文字体表
    fonts_ready: bool,
    /// 上次画的是什么。没变就不用重画，这是省电的关键
    drawn: Option<Content>,
    cursor: CursorIcon,
    platform: Option<egui::PlatformOutput>,
}

/// 决定一层文字长什么样的全部因素
#[derive(PartialEq)]
struct Content {
    size: [u32; 2],
    theme: Theme,
    style: f32,
    song: Option<usize>,
    playing: bool,
    /// 歌单和封面的版本号，有新内容就会变
    versions: [u32; 2],
    /// 画的是哪份列表
    listing: usize,
    /// 各层自己的动画进度
    motion: Vec<f32>,
}

pub struct Layers {
    pub library: Layer,
    pub playing: Layer,
    pub bar: Layer,
    fonts: egui::FontDefinitions,
    /// 切换歌单与歌词层按需创建，平时不占内存与字体贴图
    leaving: Option<Layer>,
    entering: Option<Layer>,
    pixel_words: Option<Layer>,
    frosted_words: Option<Layer>,
}

/// 当前这一帧真正需要绘制到纹理的层（其余层延迟分配显存）
pub fn needed(view: &View) -> [bool; COUNT] {
    let k = view.expand.value;
    let style = view.style.value;
    let library = k < 0.75;
    let playing = k > 0.25;
    let switching = library && view.browse.switching();
    let words = playing && view.words.value > 0.0;
    [library, playing, true, switching, switching, words && style < 1.0, words && style > 0.0]
}

/// 画完一帧后要告诉外面的事
pub struct Outcome {
    /// 用户点了什么
    pub action: Option<Action>,
    pub cursor: CursorIcon,
    /// 歌曲列表滚动到哪
    pub scroll: Option<f32>,
    /// 正在搜索框里打字
    pub typing: bool,
    /// 要交给系统的事，比如输入法窗口放在哪
    pub platform: Option<egui::PlatformOutput>,
}

/// 各层这一帧收到的鼠标输入
pub struct Inputs {
    pub library: RawInput,
    pub playing: RawInput,
    pub bar: RawInput,
}

impl Layer {
    pub fn new(device: &Device) -> Self {
        let ctx = egui::Context::default();
        let options = RendererOptions { dithering: false, ..Default::default() };
        Self {
            ctx,
            renderer: egui_wgpu::Renderer::new(device, FORMAT, options),
            fonts_ready: false,
            drawn: None,
            cursor: CursorIcon::Default,
            platform: None,
        }
    }

    /// 内容或鼠标有变化时才运行 `show` 并重画
    fn update(
        &mut self,
        (device, queue): (&Device, &Queue),
        fonts: &egui::FontDefinitions,
        target: &TextureView,
        input: RawInput,
        content: Content,
        show: impl FnMut(&mut egui::Ui),
    ) {
        let same = self.drawn.as_ref() == Some(&content);
        if same && input.events.is_empty() && !self.ctx.has_requested_repaint() {
            return;
        }
        if !self.fonts_ready {
            self.ctx.set_fonts(fonts.clone());
            self.fonts_ready = true;
        }
        if self.drawn.as_ref().is_none_or(|drawn| drawn.theme != content.theme || drawn.style != content.style) {
            ui::dress(&self.ctx, content.theme, content.style);
        }
        let mut output = self.ctx.run_ui(input, show);
        self.cursor = output.platform_output.cursor_icon;
        self.platform = Some(std::mem::take(&mut output.platform_output));
        self.paint(device, queue, target, output, content.size);
        self.drawn = Some(content);
    }

    fn paint(&mut self, device: &Device, queue: &Queue, target: &TextureView, mut output: FullOutput, size: [u32; 2]) {
        for (id, deltas) in &output.textures_delta.set {
            for delta in deltas {
                self.renderer.update_texture(device, queue, *id, delta);
            }
        }
        let screen = ScreenDescriptor { size_in_pixels: size, pixels_per_point: output.pixels_per_point };
        let shapes = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
        let extra = self.renderer.update_buffers(device, queue, &mut encoder, &shapes, &screen);
        {
            let pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("text"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.renderer.render(&mut pass.forget_lifetime(), &shapes, &screen);
        }
        queue.submit(extra.into_iter().chain([encoder.finish()]));
        for id in &output.textures_delta.free {
            self.renderer.free_texture(id);
        }
        output.textures_delta.clear(); // 告诉 egui 这些更新都处理过了
    }
}

impl Layers {
    pub fn new(device: &Device) -> Self {
        let fonts = ui::fonts();
        Self {
            library: Layer::new(device),
            playing: Layer::new(device),
            bar: Layer::new(device),
            fonts,
            leaving: None,
            entering: None,
            pixel_words: None,
            frosted_words: None,
        }
    }

    /// egui 自己有动画没播完，比如列表的惯性滚动。只看当前这一页，看不见的不算
    pub fn moving(&self, expanded: bool) -> bool {
        let page = if expanded { &self.playing } else { &self.library };
        page.ctx.has_requested_repaint() || self.bar.ctx.has_requested_repaint()
    }

    /// 画出需要的层
    pub fn draw(
        &mut self,
        gpu: (&Device, &Queue),
        targets: &[Option<TextureView>; COUNT],
        world: &World,
        view: &View,
        g: &Geometry,
        mut inputs: Inputs,
    ) -> Outcome {
        let (player, browse) = (&world.player, &view.browse);
        let style = view.style.value;
        let theme = Theme::new(&view.params, style);
        let size = g.window.map(|n| n as u32);
        let k = view.expand.value;
        // 小柱子之类的装饰每秒变 10 次就够了
        let beat = if player.playing { (view.params.time * 10.0).floor() / 10.0 } else { 0.0 };
        // 文字按各自页面的最终位置排版，移动交给着色器，过渡时就不会重新换行
        let scene = |k: f32| Scene { world, view, g: Geometry::new(size[0], size[1], g.dpi, k), theme, beat };

        // 正在离开的那一页不再响应鼠标
        let leaving = if view.expanded() { &mut inputs.library } else { &mut inputs.playing };
        leaving.events = vec![Event::PointerGone];

        let content = |listing: usize, motion: Vec<f32>| Content {
            size,
            theme,
            style,
            song: player.current(),
            playing: player.playing,
            versions: [world.library.version, world.covers.version()],
            listing,
            motion,
        };
        // 按钮动画进行时每帧都不同，用时间来区分
        let taps = if view.controls.moving() { view.params.time } else { 0.0 };
        let mut scroll = None;
        let mut typing = false;
        let mut action = None;
        let mut cursors = [CursorIcon::Default; 3];

        // 完全看不见的层直接跳过
        if k < 0.75 {
            let scene = scene(0.0);
            let motion = vec![
                beat,
                browse.switch.value,
                browse.scroll(&browse.current),
                style,
                taps,
                view.find as u8 as f32,
                link_tag(&world.link),
                world.quality as usize as f32,
                world.library.cloud_loading as u8 as f32,
                world.book.translation as u8 as f32,
                world.close_to_tray as u8 as f32,
            ];
            self.library.update(gpu, &self.fonts, targets[0].as_ref().expect("library target"), inputs.library, content(browse.stamp as usize, motion), |ui| {
                let page = ui::library(ui, &scene);
                action = page.action.or(action.take());
                scroll = Some(page.scroll);
            });
            cursors[0] = self.library.cursor;
            typing = ui::typing(&self.library.ctx);

            if browse.switching() {
                let leaving = self.leaving.get_or_insert_with(|| Layer::new(gpu.0));
                let entering = self.entering.get_or_insert_with(|| Layer::new(gpu.0));
                let sides = [
                    (leaving, targets[3].as_ref().expect("leaving target"), &browse.previous),
                    (entering, targets[4].as_ref().expect("entering target"), &browse.current),
                ];
                for (layer, target, listing) in sides {
                    let motion = vec![beat, browse.scroll(listing), style];
                    layer.update(gpu, &self.fonts, target, blank_input(g), content(browse.stamp as usize, motion), |ui| ui::ghost(ui, &scene, listing));
                }
            }
        }
        if k > 0.25 {
            let scene = scene(1.0);
            // 磨砂风的剩余时间是普通文字，每秒变一次
            let second = if style > 0.0 { player.position.floor() } else { 0.0 };
            // 节点移动时每帧都不同，用时间来区分
            let stir = if view.graph.moving() { view.params.time } else { 0.0 };
            let away = view.graph.away as u8 as f32;
            let motion = vec![view.graph.focus.value, stir, away, player.stamp as f32, player.index as f32, style, second];
            let page = content(player.playlist.unwrap_or(usize::MAX), motion);
            self.playing.update(gpu, &self.fonts, targets[1].as_ref().expect("playing target"), inputs.playing, page, |ui| {
                action = ui::now_playing(ui, &scene).or(action.take());
            });
            cursors[1] = self.playing.cursor;

            if view.words.value > 0.0 {
                let lyrics = [
                    view.verse.value,
                    view.verse_age.min(1.0),
                    notice_id(&world.book.lyrics),
                    world.book.translation as u8 as f32,
                ];
                if style < 1.0 {
                    // 用很低的分辨率排版，得到真正的像素字
                    let mut input = blank_input(g);
                    let root = input.viewports.entry(egui::ViewportId::ROOT).or_default();
                    root.native_pixels_per_point = Some(g.dpi / g.wave_scale);
                    let mut words = content(0, lyrics.to_vec());
                    words.size = coarse(size, g.wave_scale);
                    let layer = self.pixel_words.get_or_insert_with(|| Layer::new(gpu.0));
                    layer.update(gpu, &self.fonts, targets[PIXEL_WORDS].as_ref().expect("pixel words target"), input, words, |ui| ui::pixel_words(ui, &scene));
                }
                if style > 0.0 {
                    let words = content(0, lyrics.to_vec());
                    let layer = self.frosted_words.get_or_insert_with(|| Layer::new(gpu.0));
                    layer.update(gpu, &self.fonts, targets[6].as_ref().expect("frosted words target"), blank_input(g), words, |ui| ui::frosted_words(ui, &scene));
                }
            }
        }
        let mut motion = vec![
            k,
            style,
            taps,
            view.cover.value,
            view.controls.icon.value,
            view.words.value,
            view.maximized as u8 as f32,
            player.buffering as u8 as f32,
            player.trial as u8 as f32,
            (world.volume * 100.0).round(),
            world.muted as u8 as f32,
            notice_tag(&world.notice),
        ];
        if style > 0.0 {
            let progress = (view.progress * 1200.0).round();
            motion.extend([beat, progress, view.grip, view.hover.unwrap_or(-1.0), view.label_shown(player) as u8 as f32]);
        }
        let scene = scene(k);
        self.bar.update(gpu, &self.fonts, targets[2].as_ref().expect("bar target"), inputs.bar, content(0, motion), |ui| {
            action = ui::bar(ui, &scene).or(action.take());
        });
        cursors[2] = self.bar.cursor;
        let cursor = cursors.into_iter().find(|c| *c != CursorIcon::Default).unwrap_or_default();
        Outcome { action, cursor, scroll, typing, platform: self.library.platform.take() }
    }
}

/// 没有任何鼠标键盘事件的输入
pub fn blank_input(g: &Geometry) -> RawInput {
    let [w, h] = g.window;
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h) / g.dpi);
    let mut input = RawInput { screen_rect: Some(screen), ..Default::default() };
    input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(g.dpi);
    input
}

/// 像素风歌词那张图的大小
pub fn coarse(size: [u32; 2], cell: f32) -> [u32; 2] {
    size.map(|n| (n as f32 / cell).ceil() as u32)
}

/// 歌词的状态变了（比如从“正在找”变成找到了），也要重画
fn notice_id(lyrics: &Lyrics) -> f32 {
    lyrics.notice().map_or(lyrics.lines().len() as f32, |notice| -(notice.len() as f32))
}

fn link_tag(link: &Link) -> f32 {
    match link {
        Link::Demo => 0.0,
        Link::Connecting => 1.0,
        Link::QrReady(qr) => 2.0 + (qr.cells.iter().filter(|&&c| c).count() % 997) as f32 * 0.001,
        Link::QrScanned(nick) => 3.0 + nick.len() as f32 * 0.001,
        Link::Ready { nickname } => 4.0 + nickname.len() as f32 * 0.001,
        Link::Error(err) => 5.0 + err.len() as f32 * 0.001,
    }
}

fn notice_tag(notice: &Option<(String, f32)>) -> f32 {
    match notice {
        None => 0.0,
        Some((text, left)) => (text.len() as f32) + (*left * 10.0).ceil() * 0.001,
    }
}
