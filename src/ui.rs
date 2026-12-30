//! 文字、封面和按钮，用 egui 画。这里只管内容和点击；
//! 背景和模糊、淡入淡出由 composite.wgsl 处理。

use crate::{
    browse::{Listing, ROW, Source},
    controls::{self, Tap},
    covers::Cover,
    geometry::{BANNER, Geometry, TOP, WIN_BTN},
    mood::Params,
    netease::QrMatrix,
    player::{Mode, clock},
    settings::Quality,
    timeline,
    view::View,
    world::{Link, World},
};
use egui::{
    Align2, Color32, ColorImage, CornerRadius, CursorIcon, FontFamily, FontId, Id, Painter, Pos2, Rect, Response, Sense,
    Shape, Stroke, TextureHandle, TextureOptions, Ui, UiBuilder,
    epaint::{CubicBezierShape, RectShape},
    lerp, pos2, vec2,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// 播放某个歌单的第几首
    Play(usize, usize),
    /// 播放一组临时列表（如网易云全站搜索结果）里的第几首
    PlaySongs(Vec<usize>, usize),
    /// 跳到队列里的第几首
    Jump(usize),
    /// 把某首歌插到下一首 / 加到队尾
    PlayNext(usize),
    PlayLater(usize),
    /// 从队列里拿掉第几首
    Remove(usize),
    Mode(Mode),
    /// 滑动时间线（单位：格），或回到正在播放的歌
    Scroll(f32),
    Home,
    /// 打开某个歌单 / 强制刷新某一张歌单
    Open(usize),
    RefreshPlaylist(usize),
    Toggle,
    Next,
    Previous,
    Expand(bool),
    Like(usize),
    /// 搜索框内容变了
    Search(String),
    /// 触发网易云全站搜索
    CloudSearch(String),
    /// 开关歌词 / 开关双语翻译
    Lyrics(bool),
    Translation(bool),
    /// 音量调节与静音
    Volume(f32),
    ToggleMute,
    /// 关闭按钮是否隐藏到托盘
    CloseToTray(bool),
    /// 选择本地音乐文件夹
    PickMusicFolder,
    /// 进入演示模式 / 切回网易云登录
    Demo,
    ConnectNetease,
    /// 刷新登录二维码 / 刷新歌单 / 退出登录 / 切换音质
    RetryQr,
    Refresh,
    Logout,
    Quality(Quality),
    /// 是否用磨砂风
    Frosted(bool),
    /// 窗口控制：最小化、最大化/还原、关闭
    Minimize,
    Maximize,
    Close,
}

/// 画界面需要的一切
pub struct Scene<'a> {
    pub world: &'a World,
    pub view: &'a View,
    pub g: Geometry,
    pub theme: Theme,
    /// 小动画用的时间，每秒跳几次
    pub beat: f32,
}

impl Scene<'_> {
    fn style(&self) -> f32 {
        self.view.style.value
    }
}

/// 当前歌曲和风格下的颜色
#[derive(Clone, Copy, PartialEq)]
pub struct Theme {
    ink: Color32,
    accent: Color32,
    /// 场景上的标题
    title: Color32,
    shadow: Color32,
    /// 播放条上的文字
    bar: Color32,
    bar_soft: Color32,
    /// 播放条上的按钮：底色和图标
    button: Color32,
    button_icon: Color32,
    /// 歌单页的大播放按钮
    play: Color32,
    play_icon: Color32,
    /// 菜单和提示的底色
    paper: Color32,
}

fn blend(a: Color32, b: Color32, k: f32) -> Color32 {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k).round() as u8;
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

impl Theme {
    /// `style`：0 = 像素风，1 = 磨砂风
    pub fn new(params: &Params, style: f32) -> Self {
        let color = |c: [f32; 4]| Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8);
        let [dark, _, middle, _, warm, light] = params.palette.map(color);
        let (ink, panel) = (color(params.ink), color(params.panel));
        // 深色面板上，强调色要换成亮的才看得见
        let accent = if params.panel[1] < 0.5 { warm } else { middle };
        Self {
            ink,
            accent,
            title: blend(light, ink, style),
            shadow: soft(dark, 0.7 * (1.0 - style)),
            bar: blend(light, ink, style),
            bar_soft: blend(warm, blend(ink, panel, 0.3), style),
            button: blend(light, ink, style),
            button_icon: blend(dark, panel, style),
            play: blend(dark, accent, style),
            play_icon: blend(light, panel, style),
            paper: panel,
        }
    }
}

pub fn fonts() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    let mut opened: HashMap<String, &'static [u8]> = HashMap::new();
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let mut add = |name: &str, file: &str, index: u32| {
        let path = format!(r"{dir}\Fonts\{file}");
        // 字体来自系统；读不到就跳过，用 egui 自带的
        let bytes = opened.get(&path).copied().or_else(|| map_file(&path));
        if let Some(bytes) = bytes {
            opened.insert(path, bytes);
            let mut data = egui::FontData::from_static(bytes);
            data.index = index;
            fonts.font_data.insert(name.into(), Arc::new(data));
            return true;
        }
        false
    };
    let latin = add("latin", "segoeui.ttf", 0);
    let latin_bold = add("latin bold", "segoeuib.ttf", 0);
    let chinese = add("chinese", "msyh.ttc", 0);
    let bold = add("bold", "msyhbd.ttc", 0);
    let korean = add("korean", "malgun.ttf", 0);

    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let family = |names: &[(&str, bool)]| {
        let found = names.iter().filter(|(_, ok)| *ok).map(|(name, _)| name.to_string());
        found.chain(fallback.clone()).collect::<Vec<_>>()
    };
    let regular = family(&[("latin", latin), ("chinese", chinese), ("korean", korean)]);
    let heavy = family(&[
        ("latin bold", latin_bold),
        ("bold", bold),
        ("latin", latin),
        ("chinese", chinese),
        ("korean", korean),
    ]);
    fonts.families.insert(FontFamily::Proportional, regular);
    fonts.families.insert(FontFamily::Name("bold".into()), heavy);
    fonts
}

/// 把文件映射进内存而不是整个读进来：字体有几十 MB，实际用到的只是一小部分
fn map_file(path: &str) -> Option<&'static [u8]> {
    let file = std::fs::File::open(path).ok()?;
    // 安全性：这些是系统自带的只读字体，运行期间不会被改写
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    Some(Box::leak(Box::new(map)))
}

fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

fn soft(color: Color32, amount: f32) -> Color32 {
    color.gamma_multiply(amount)
}

fn text(painter: &Painter, at: Pos2, align: Align2, words: &str, font: FontId, color: Color32) -> Rect {
    painter.text(at, align, words, font, color)
}

/// 左对齐的一行字，超过 `width` 就截断加省略号
fn line(painter: &Painter, at: Pos2, words: &str, font: FontId, color: Color32, width: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(words.replace('\n', " "), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(10.0));
    let galley = painter.layout_job(job);
    let corner = at - vec2(0.0, galley.size().y * 0.5);
    painter.galley(corner, galley, color);
}

/// 已经传给显卡的封面。每层文字各有一份
#[derive(Clone, Default)]
struct Textures(Arc<Mutex<HashMap<String, TextureHandle>>>);

fn texture(painter: &Painter, name: String, sharp: bool, image: &ColorImage) -> egui::TextureId {
    let textures = painter.ctx().data_mut(|data| data.get_temp_mut_or_default::<Textures>(Id::NULL).clone());
    let mut textures = textures.0.lock().unwrap();
    if textures.len() > 120 && !textures.contains_key(&name) {
        textures.clear();
    }
    let options = if sharp { TextureOptions::NEAREST } else { TextureOptions::LINEAR };
    let load = || painter.ctx().load_texture(name.clone(), image.clone(), options);
    textures.entry(name.clone()).or_insert_with(load).id()
}

/// 画封面。像素风画 32×32 的版本，磨砂风画原图加圆角，换风格时两者交叠
struct Art<'a> {
    key: &'a str,
    cover: Option<&'a Cover>,
    big: Option<&'a ColorImage>,
}

impl Art<'_> {
    fn draw(&self, painter: &Painter, theme: Theme, area: Rect, radius: f32, style: f32, alpha: f32) {
        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let corners = CornerRadius::from(radius * style);
        let Some(cover) = self.cover else {
            painter.rect_filled(area, corners, soft(theme.ink, 0.10 * alpha));
            return;
        };
        let draw = |id: egui::TextureId, alpha: f32| {
            painter.add(RectShape::filled(area, corners, Color32::WHITE.gamma_multiply(alpha)).with_texture(id, whole));
        };
        if style < 1.0 {
            draw(texture(painter, format!("像素 {}", self.key), true, &cover.pixel), alpha);
        }
        if style > 0.0 {
            let id = match self.big {
                Some(big) => texture(painter, format!("大 {}", self.key), false, big),
                None => texture(painter, format!("小 {}", self.key), false, &cover.thumb),
            };
            draw(id, alpha * style);
        }
    }
}

fn song_art(painter: &Painter, scene: &Scene, song: usize, area: Rect, radius: f32, alpha: f32) {
    let library = &scene.world.library;
    let cover = scene.world.covers.song(library, song);
    let art = Art { key: &library.songs[song].cover(), cover: cover.as_deref(), big: None };
    art.draw(painter, scene.theme, area, radius, scene.style(), alpha);
}

/// 可以点的区域
fn hit(ui: &Ui, name: impl std::hash::Hash + std::fmt::Debug, area: Rect) -> Response {
    ui.interact(area, ui.scope_id().with(name), Sense::click()).on_hover_cursor(CursorIcon::PointingHand)
}

/// 歌单页里各部分的位置
struct Page {
    cover: Rect,
    /// 标题左端
    title: Pos2,
    play: Pos2,
    list: Rect,
}

impl Page {
    fn new(panel: Rect, style: f32) -> Self {
        let top = panel.top() + BANNER;
        // 磨砂风没有像素场景，封面放大一些
        let side = lerp(140.0..=228.0, style);
        let cover = Rect::from_min_size(pos2(panel.left() + 28.0, top + 52.0 - side), vec2(side, side));
        Self {
            cover,
            title: pos2(cover.right() + 22.0, top + 20.0),
            play: pos2(panel.right() - 49.0, top + 30.0),
            list: Rect::from_min_max(pos2(panel.left() + 14.0, top + 72.0), pos2(panel.right() - 14.0, panel.bottom() - 6.0)),
        }
    }
}

fn heading(painter: &Painter, scene: &Scene, page: &Page, listing: &Listing) {
    let (theme, library, songs) = (scene.theme, &scene.world.library, &listing.songs);
    let art = scene.world.covers.collage(library, songs);
    let (key, cover) = art.as_ref().map_or(("", None), |(key, cover)| (key.as_str(), Some(cover.as_ref())));
    if scene.style() > 0.0 {
        shadow(painter, page.cover, 12.0, scene.style());
    }
    if scene.style() < 1.0 {
        // 像素风的硬投影
        painter.rect_filled(page.cover.translate(vec2(6.0, 6.0)), 0.0, soft(theme.shadow, 0.6));
    }
    Art { key, cover, big: None }.draw(painter, theme, page.cover, 12.0, scene.style(), 1.0);

    let (name, about) = match &listing.source {
        Source::Playlist(at) => match library.playlists.get(*at) {
            Some(list) if list.loaded => (list.name.clone(), format!("{} 首，{} 分钟", songs.len(), library.minutes(songs))),
            Some(list) => (list.name.clone(), "正在读取…".into()),
            None => return,
        },
        Source::Search(words) if songs.is_empty() => (
            format!("“{words}”"),
            if scene.world.is_netease() { "歌单里没有找到，按回车或点右侧搜全站".into() } else { "没有找到，换个词试试".into() },
        ),
        Source::Search(words) => (
            format!("“{words}”"),
            if scene.world.is_netease() {
                format!("歌单内找到 {} 首 · 按回车搜网易云全站", songs.len())
            } else {
                format!("在全部歌单里找到 {} 首", songs.len())
            },
        ),
        Source::Cloud(words) if library.cloud_loading => (format!("“{words}”"), "正在搜索网易云全站…".into()),
        Source::Cloud(words) if songs.is_empty() => (format!("“{words}”"), "网易云全站没有找到相关歌曲".into()),
        Source::Cloud(words) => (format!("“{words}”"), format!("网易云全站找到 {} 首", songs.len())),
    };
    let width = page.play.x - page.title.x - 40.0;
    line(painter, page.title, &name, bold(27.0), theme.ink, width);
    line(painter, page.title + vec2(0.0, 28.0), &about, regular(13.0), soft(theme.ink, 0.65), width);
}

fn shadow(painter: &Painter, area: Rect, radius: f32, alpha: f32) {
    let shadow = egui::Shadow { offset: [0, 10], blur: 34, spread: 0, color: Color32::from_black_alpha((70.0 * alpha) as u8) };
    painter.add(shadow.as_shape(area, CornerRadius::from(radius)));
}

/// 列表里的一行
struct Row {
    area: Rect,
    number: usize,
    song: usize,
    hovered: bool,
}

impl Row {
    fn heart(area: Rect) -> Pos2 {
        pos2(area.right() - 72.0, area.center().y)
    }

    /// “下一首播放”按钮，鼠标移上来才出现
    fn next(area: Rect) -> Pos2 {
        pos2(area.right() - 106.0, area.center().y)
    }

    /// 正在放的歌，前面画跳动的小柱子
    fn draw(self, painter: &Painter, scene: &Scene) {
        let Row { area, number, song, hovered } = self;
        let (theme, player) = (scene.theme, &scene.world.player);
        let current = player.current() == Some(song);
        let radius = 8.0 * scene.style();
        if current || hovered {
            painter.rect_filled(area, radius, soft(theme.ink, if current { 0.09 } else { 0.05 }));
        }
        let at = |x: f32| pos2(x, area.center().y);
        let faint = soft(theme.ink, 0.65);
        if current {
            equalizer(painter, at(area.left() + 14.0), scene.beat, player.playing, theme.accent);
        } else {
            text(painter, at(area.left() + 28.0), Align2::RIGHT_CENTER, &number.to_string(), regular(12.5), soft(theme.ink, 0.55));
        }
        let thumb = Rect::from_center_size(at(area.left() + 56.0), vec2(32.0, 32.0));
        song_art(painter, scene, song, thumb, 5.0, 1.0);

        let song = &scene.world.library.songs[song];
        let (first, w) = (area.left() + 84.0, area.width() - 84.0 - 130.0);
        line(painter, at(first), &song.title, regular(14.5), theme.ink, w * 0.44);
        line(painter, at(first + w * 0.47), &song.artist, regular(13.0), faint, w * 0.24);
        line(painter, at(first + w * 0.73), &song.album, regular(13.0), faint, w * 0.26);
        if hovered {
            next_icon(painter, Self::next(area), soft(theme.ink, 0.6));
        }
        if song.liked || hovered {
            let color = if song.liked { theme.accent } else { soft(theme.ink, 0.5) };
            controls::heart(painter, Self::heart(area), 0.95, song.liked, scene.style(), color);
        }
        text(painter, at(area.right() - 14.0), Align2::RIGHT_CENTER, &clock(song.seconds), regular(13.0), faint);
    }
}

/// “插到下一首”：几行字，中间插进来一个箭头
fn next_icon(painter: &Painter, at: Pos2, color: Color32) {
    let stroke = Stroke::new(1.6, color);
    for (y, left) in [(-6.0, -8.0), (6.0, -8.0)] {
        painter.line_segment([at + vec2(left, y), at + vec2(8.0, y)], stroke);
    }
    painter.line_segment([at + vec2(-1.0, 0.0), at + vec2(8.0, 0.0)], stroke);
    painter.add(Shape::line(vec![at + vec2(-7.0, -3.0), at + vec2(-3.5, 0.0), at + vec2(-7.0, 3.0)], stroke));
}

/// 右键菜单和悬停提示的外观跟随当前配色和风格。
/// 它们由 egui 自己开窗画底色，所以底色和文字要在这里一起设，只改一样就会看不清
pub fn dress(ctx: &egui::Context, theme: Theme, style: f32) {
    let radius = CornerRadius::from(10.0 * style);
    let frosted = style > 0.5;
    ctx.global_style_mut(|look| {
        let visuals = &mut look.visuals;
        visuals.override_text_color = Some(theme.ink);
        visuals.window_fill = theme.paper;
        visuals.panel_fill = Color32::TRANSPARENT;
        visuals.window_stroke = Stroke::new(if frosted { 1.0 } else { 2.0 }, soft(theme.ink, if frosted { 0.15 } else { 1.0 }));
        visuals.menu_corner_radius = radius;
        visuals.window_corner_radius = radius;
        visuals.popup_shadow = if frosted {
            egui::Shadow { offset: [0, 6], blur: 22, spread: 0, color: Color32::from_black_alpha(60) }
        } else {
            egui::Shadow { offset: [4, 4], blur: 0, spread: 0, color: Color32::from_black_alpha(90) }
        };
        let row = CornerRadius::from(6.0 * style);
        for (state, tint) in [(&mut visuals.widgets.inactive, 0.0), (&mut visuals.widgets.hovered, 0.22), (&mut visuals.widgets.active, 0.38)] {
            state.weak_bg_fill = blend(theme.paper, theme.accent, tint);
            state.bg_fill = state.weak_bg_fill;
            state.bg_stroke = Stroke::NONE;
            state.corner_radius = row;
            state.expansion = 0.0;
        }
        look.animation_time = 0.0; // 菜单立刻完整显示，不要半透明的淡入
        look.spacing.menu_margin = egui::Margin::same(6);
        look.spacing.button_padding = vec2(10.0, 6.0);
        look.text_styles.insert(egui::TextStyle::Button, regular(13.5));
        look.text_styles.insert(egui::TextStyle::Body, regular(12.5));
    });
}

/// 两种风格的切换开关，两页都在左下角同一个位置
fn style_switch(ui: &Ui, scene: &Scene, bottom: f32) -> Option<Action> {
    let mut action = None;
    let (theme, style) = (scene.theme, scene.style());
    let area = Rect::from_min_size(pos2(12.0, bottom - 34.0), vec2(180.0, 34.0));
    let painter = ui.painter();
    painter.rect_filled(area, 10.0 * style, soft(theme.ink, 0.10));
    let half = vec2(area.width() * 0.5, area.height());
    let knob = Rect::from_min_size(area.min + vec2(half.x * style, 0.0), half).shrink(3.0);
    painter.rect_filled(knob, 7.0 * style, soft(theme.ink, 0.88));
    for (i, name) in ["像素", "磨砂"].into_iter().enumerate() {
        let side = Rect::from_min_size(area.min + vec2(half.x * i as f32, 0.0), half);
        if hit(ui, ("style", i), side).clicked() {
            action = Some(Action::Frosted(i == 1));
        }
        let picked = 1.0 - (style - i as f32).abs();
        text(painter, side.center(), Align2::CENTER_CENTER, name, regular(13.0), blend(theme.ink, theme.button_icon_on_ink(), picked));
    }
    action
}

impl Theme {
    /// 放在文字色底上的颜色
    fn button_icon_on_ink(&self) -> Color32 {
        let bright = |c: Color32| c.r() as u32 + c.g() as u32 + c.b() as u32;
        if bright(self.ink) > 384 { Color32::from_gray(24) } else { Color32::from_gray(250) }
    }
}

/// 是否正在搜索框里打字。这时键盘归它，不触发快捷键
pub fn typing(ctx: &egui::Context) -> bool {
    ctx.memory(|memory| memory.focused()) == Some(search_box())
}

fn search_box() -> Id {
    Id::unique("search box")
}

/// 侧栏顶部的搜索框
fn search(ui: &mut Ui, scene: &Scene) -> Option<Action> {
    let Scene { view, theme, .. } = scene;
    let style = scene.style();
    let area = Rect::from_min_size(pos2(12.0, TOP), vec2(180.0, 32.0));
    let focused = typing(ui.ctx());
    ui.painter().rect_filled(area, 9.0 * style, soft(theme.ink, if focused { 0.16 } else { 0.10 }));
    if focused {
        ui.painter().rect_stroke(area, 9.0 * style, Stroke::new(1.5, soft(theme.accent, 0.9)), egui::StrokeKind::Inside);
    }
    let glass = pos2(area.left() + 16.0, area.center().y - 1.0);
    ui.painter().circle_stroke(glass, 4.5, Stroke::new(1.6, soft(theme.ink, 0.65)));
    ui.painter().line_segment([glass + vec2(3.4, 3.4), glass + vec2(7.0, 7.0)], Stroke::new(1.6, soft(theme.ink, 0.65)));

    let mut query = view.browse.query.clone();
    let room = Rect::from_min_max(area.min + vec2(28.0, 6.0), area.max - vec2(if query.is_empty() { 6.0 } else { 28.0 }, 4.0));
    ui.visuals_mut().extreme_bg_color = Color32::TRANSPARENT;
    ui.visuals_mut().text_cursor.stroke = Stroke::new(1.5, theme.ink);
    ui.visuals_mut().selection.bg_fill = soft(theme.accent, 0.35);
    if query.is_empty() {
        let at = pos2(room.left() + 2.0, area.center().y);
        text(ui.painter(), at, Align2::LEFT_CENTER, "搜索歌曲", regular(13.0), soft(theme.ink, 0.6));
    }
    let edit = egui::TextEdit::singleline(&mut query)
        .id(search_box())
        .frame(egui::Frame::NONE)
        .font(regular(13.0))
        .text_color(theme.ink)
        .desired_width(room.width());
    let response = ui.put(room, edit);
    if view.find {
        response.request_focus();
    }
    let enter = focused && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if !view.browse.query.is_empty() {
        let at = pos2(area.right() - 15.0, area.center().y);
        let clear = hit(ui, "clear search", Rect::from_center_size(at, vec2(26.0, 28.0)));
        let stroke = Stroke::new(1.6, soft(theme.ink, if clear.hovered() { 1.0 } else { 0.6 }));
        ui.painter().line_segment([at - vec2(4.0, 4.0), at + vec2(4.0, 4.0)], stroke);
        ui.painter().line_segment([at + vec2(-4.0, 4.0), at + vec2(4.0, -4.0)], stroke);
        if clear.clicked() {
            return Some(Action::Search(String::new()));
        }
    }
    if enter && scene.world.is_netease() && !query.trim().is_empty() {
        return Some(Action::CloudSearch(query));
    }
    (query != view.browse.query).then_some(Action::Search(query))
}

/// 侧栏底部的来源状态（点击弹出音质 / 本地音乐文件夹 / 扫码登录 / 刷新 / 退出菜单）
fn connection(ui: &Ui, scene: &Scene, bottom: f32) -> Option<Action> {
    let mut result = None;
    let theme = scene.theme;
    let area = Rect::from_min_size(pos2(12.0, bottom - 74.0), vec2(180.0, 32.0));
    let (words, direct_action, strength, has_menu) = match &scene.world.link {
        Link::Demo => ("演示数据 · 登网易云".to_string(), Some(Action::ConnectNetease), 0.35, false),
        Link::Connecting => ("网易云 · 连接中…".to_string(), None, 0.55, true),
        Link::QrReady(_) => ("网易云 · 扫码登录".to_string(), None, 0.65, true),
        Link::QrScanned(_) => ("网易云 · 待确认".to_string(), None, 0.85, true),
        Link::Ready { nickname } => (format!("网易云 · {nickname}"), None, 1.0, true),
        Link::Error(_) => ("网易云 · 连接失败".to_string(), None, 0.35, true),
    };
    let response = hit(ui, "connection", area);
    if response.hovered() && (direct_action.is_some() || has_menu) {
        ui.painter().rect_filled(area, 8.0 * scene.style(), soft(theme.ink, 0.08));
    }
    let dot = Rect::from_center_size(pos2(area.left() + 16.0, area.center().y), vec2(8.0, 8.0));
    ui.painter().rect_filled(dot, 4.0 * scene.style(), soft(theme.accent, strength));
    line(ui.painter(), pos2(area.left() + 30.0, area.center().y), &words, regular(12.0), soft(theme.ink, 0.78), 146.0);
    if has_menu {
        egui::Popup::menu(&response)
            .align(egui::RectAlign::TOP_START)
            .gap(6.0)
            .show(|ui| {
                ui.set_min_width(184.0);
                match &scene.world.link {
                    Link::Ready { .. } => {
                        let next_q = scene.world.quality.following();
                        if ui.button(format!("音质：{}（切换）", scene.world.quality.name())).clicked() {
                            result = Some(Action::Quality(next_q));
                            ui.close();
                        }
                        if ui.button(format!("双语歌词：{}", if scene.world.book.translation { "开" } else { "关" })).clicked() {
                            result = Some(Action::Translation(!scene.world.book.translation));
                            ui.close();
                        }
                        if ui.button(format!("关闭时隐藏到托盘：{}", if scene.world.close_to_tray { "开" } else { "关" })).clicked() {
                            result = Some(Action::CloseToTray(!scene.world.close_to_tray));
                            ui.close();
                        }
                        if ui.button(format!("本地音乐：{}…", scene.world.music_dir_label())).clicked() {
                            result = Some(Action::PickMusicFolder);
                            ui.close();
                        }
                        if ui.button("刷新歌单 (F5)").clicked() {
                            result = Some(Action::Refresh);
                            ui.close();
                        }
                        if ui.button("切换到演示模式").clicked() {
                            result = Some(Action::Demo);
                            ui.close();
                        }
                        if ui.button("退出网易云登录").clicked() {
                            result = Some(Action::Logout);
                            ui.close();
                        }
                    }
                    Link::QrReady(qr) => {
                        ui.vertical_centered(|ui| {
                            ui.label("手机网易云扫一扫登录");
                            let (rect, _) = ui.allocate_exact_size(vec2(168.0, 168.0), Sense::hover());
                            draw_qr(ui.painter(), rect.center(), 160.0, qr, scene.style(), theme);
                        });
                        if ui.button("刷新二维码").clicked() {
                            result = Some(Action::RetryQr);
                        }
                        if ui.button(format!("本地音乐：{}…", scene.world.music_dir_label())).clicked() {
                            result = Some(Action::PickMusicFolder);
                            ui.close();
                        }
                        if ui.button("重新扫描本地音乐 (F5)").clicked() {
                            result = Some(Action::Refresh);
                            ui.close();
                        }
                        if ui.button("切换到演示模式").clicked() {
                            result = Some(Action::Demo);
                            ui.close();
                        }
                    }
                    Link::QrScanned(nick) => {
                        ui.label(if nick.is_empty() { "已扫码，请在手机上确认".into() } else { format!("{nick} · 请在手机确认") });
                        if ui.button("重新获取二维码").clicked() {
                            result = Some(Action::RetryQr);
                            ui.close();
                        }
                        if ui.button(format!("本地音乐：{}…", scene.world.music_dir_label())).clicked() {
                            result = Some(Action::PickMusicFolder);
                            ui.close();
                        }
                    }
                    Link::Connecting | Link::Error(_) => {
                        if let Link::Error(err) = &scene.world.link {
                            ui.label(err);
                        }
                        if ui.button("重试连接网易云").clicked() {
                            result = Some(Action::RetryQr);
                            ui.close();
                        }
                        if ui.button(format!("本地音乐：{}…", scene.world.music_dir_label())).clicked() {
                            result = Some(Action::PickMusicFolder);
                            ui.close();
                        }
                        if ui.button("切换到演示模式").clicked() {
                            result = Some(Action::Demo);
                            ui.close();
                        }
                    }
                    Link::Demo => {}
                }
            });
    } else if response.clicked() {
        result = direct_action;
    }
    result
}

/// 在面板中央画二维码点阵（自带白底与安静区，像素/磨砂两种风格都清晰可扫）
fn draw_qr(painter: &Painter, center: Pos2, side: f32, qr: &QrMatrix, style: f32, theme: Theme) {
    let card = Rect::from_center_size(center, vec2(side, side));
    if style > 0.0 {
        shadow(painter, card, 12.0, style);
    } else {
        painter.rect_filled(card.translate(vec2(5.0, 5.0)), 0.0, soft(theme.shadow, 0.55));
    }
    painter.rect_filled(card, 12.0 * style, Color32::WHITE);
    let pad = 14.0;
    let inner = side - pad * 2.0;
    let cell = inner / qr.width as f32;
    let origin = card.min + vec2(pad, pad);
    let dark = Color32::from_gray(18);
    for y in 0..qr.width {
        for x in 0..qr.width {
            if qr.cells[y * qr.width + x] {
                let min = origin + vec2(x as f32 * cell, y as f32 * cell);
                let max = origin + vec2((x + 1) as f32 * cell, (y + 1) as f32 * cell);
                painter.rect_filled(Rect::from_min_max(min, max), 0.0, dark);
            }
        }
    }
}

/// 还没有歌单时的引导与网易云扫码登录页
fn welcome(ui: &Ui, scene: &Scene, area: Rect) -> Option<Action> {
    let theme = scene.theme;
    let painter = ui.painter();
    let top = pos2(area.center().x, area.top() + 14.0);

    let (title, about, qr, buttons): (&str, String, Option<&QrMatrix>, Vec<(&str, Action)>) = match &scene.world.link {
        Link::Connecting => (
            "正在连接网易云音乐…",
            "正在检查登录会话或获取登录二维码，请稍候。".into(),
            None,
            vec![("先体验演示", Action::Demo)],
        ),
        Link::QrReady(matrix) => (
            "扫码登录网易云音乐",
            "打开手机网易云音乐 App 扫一扫，登录后即可读取你的歌单并播放。".into(),
            Some(matrix),
            vec![("刷新二维码", Action::RetryQr), ("演示模式", Action::Demo)],
        ),
        Link::QrScanned(nick) => (
            "已扫码，请在手机上确认",
            if nick.is_empty() {
                "请在手机网易云音乐上点击“确认登录”。".into()
            } else {
                format!("账号：{nick} · 请在手机上点击“确认登录”。")
            },
            None,
            vec![("重新获取", Action::RetryQr)],
        ),
        Link::Ready { nickname } => (
            "正在同步歌单…",
            format!("已登录网易云（{nickname}），如果没有自动出现请点刷新。"),
            None,
            vec![("刷新歌单", Action::Refresh), ("演示模式", Action::Demo)],
        ),
        Link::Error(reason) => (
            "连接网易云失败",
            reason.clone(),
            None,
            vec![("重试", Action::RetryQr), ("演示模式", Action::Demo)],
        ),
        Link::Demo => ("还没有歌单", "演示歌单为空。".into(), None, vec![]),
    };

    text(painter, top, Align2::CENTER_CENTER, title, bold(24.0), theme.ink);
    let mut job = egui::text::LayoutJob::simple(about, regular(13.5), soft(theme.ink, 0.72), 460.0);
    job.halign = egui::Align::Center;
    let galley = painter.layout_job(job);
    let mut below = top.y + 24.0 + galley.size().y;
    painter.galley(pos2(top.x, top.y + 22.0), galley, theme.ink);

    if let Some(matrix) = qr {
        let side = (area.height() - (below - area.top()) - 122.0).clamp(132.0, 196.0);
        let center = pos2(top.x, below + 14.0 + side * 0.5);
        draw_qr(painter, center, side, matrix, scene.style(), theme);
        below = center.y + side * 0.5 + 10.0;
    }

    let mut action = None;
    let mut x = top.x - (buttons.len() as f32 * 144.0 - 12.0) * 0.5;
    for (i, (name, goal)) in buttons.into_iter().enumerate() {
        let btn = Rect::from_min_size(pos2(x, below + 12.0), vec2(132.0, 38.0));
        let response = hit(ui, ("welcome", i), btn);
        let face = if i == 0 { theme.play } else { soft(theme.ink, 0.12) };
        let btn = if response.hovered() { btn.expand(1.5) } else { btn };
        painter.rect_filled(btn, 19.0 * scene.style(), face);
        text(painter, btn.center(), Align2::CENTER_CENTER, name, regular(14.0), if i == 0 { theme.play_icon } else { theme.ink });
        if response.clicked() {
            action = Some(goal);
        }
        x += 144.0;
    }
    if !matches!(scene.world.link, Link::Demo) {
        let pick = Rect::from_center_size(pos2(top.x, below + 72.0), vec2(196.0, 28.0));
        let response = hit(ui, "welcome_pick_local", pick);
        if response.hovered() {
            painter.rect_filled(pick, 14.0 * scene.style(), soft(theme.ink, 0.08));
        }
        text(painter, pick.center(), Align2::CENTER_CENTER, "或打开本地音乐文件夹…", regular(12.5), soft(theme.ink, 0.72));
        if response.clicked() {
            action = Some(Action::PickMusicFolder);
        }
    }
    action
}

/// 歌单页这一帧的结果
pub struct Shown {
    pub action: Option<Action>,
    /// 歌曲列表滚动到哪
    pub scroll: f32,
}

/// 歌单页的主层：侧栏、头部、歌曲列表。
/// 换列表时，这一层只画两边都有的歌，让它们滑过去；其余由 `ghost` 画
pub fn library(ui: &mut Ui, scene: &Scene) -> Shown {
    let Scene { world, view, g, theme, .. } = scene;
    let (library, player, browse, theme) = (&world.library, &world.player, &view.browse, *theme);
    let painter = ui.painter().clone();
    let panel = g.panel.points(g.dpi);
    let page = Page::new(panel, scene.style());
    let current = &browse.current;

    let mut action = style_switch(ui, scene, panel.bottom()).or(connection(ui, scene, panel.bottom()));
    // 头部：整块都能点
    let banner = Rect::from_min_size(panel.min, vec2(panel.width(), BANNER - 30.0));
    if hit(ui, "banner", banner).clicked() {
        action = Some(Action::Expand(true));
    }
    if library.playlists.is_empty() {
        let action = action.or(welcome(ui, scene, page.list));
        return Shown { action, scroll: 0.0 };
    }
    if let Some(typed) = search(ui, scene) {
        action = Some(typed);
    }

    // 侧栏：选中的底色在两个歌单之间滑动；看搜索结果时没有选中的歌单，底色淡出
    text(&painter, pos2(24.0, TOP + 54.0), Align2::LEFT_CENTER, "歌单", regular(12.0), soft(theme.ink, 0.65));
    if world.is_netease() {
        let at = pos2(panel.left() - 24.0, TOP + 54.0);
        let btn = Rect::from_center_size(at, vec2(24.0, 24.0));
        let response = hit(ui, "refresh_playlists", btn).on_hover_text("刷新歌单 (F5)");
        if response.hovered() {
            painter.rect_filled(btn, 6.0 * scene.style(), soft(theme.ink, 0.10));
        }
        refresh_icon(&painter, at, soft(theme.ink, if response.hovered() { 0.95 } else { 0.60 }));
        if response.clicked() {
            action = Some(Action::Refresh);
        }
    }
    let side = Rect::from_min_max(pos2(12.0, TOP + 70.0), pos2(panel.left() - 12.0, panel.bottom() - 82.0));
    let k = browse.switch.value;
    let (from, to) = (browse.previous.playlist(), current.playlist());
    let place = match (from, to) {
        (Some(from), Some(to)) => lerp(from as f32..=to as f32, k),
        (from, to) => to.or(from).unwrap_or(0) as f32,
    };
    let strength = lerp(from.is_some() as u8 as f32..=to.is_some() as u8 as f32, k);
    ui.scope_builder(UiBuilder::new().max_rect(side), |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
        egui::ScrollArea::vertical().id_salt("playlists").auto_shrink(false).show(ui, |ui| {
            let top = ui.cursor().top();
            let pill = Rect::from_min_size(pos2(side.left(), top + place * 32.0), vec2(side.width(), 30.0));
            ui.painter().rect_filled(pill, 8.0 * scene.style(), soft(theme.ink, 0.13 * strength));
            for (i, playlist) in library.playlists.iter().enumerate() {
                let (row, response) = ui.allocate_exact_size(vec2(side.width(), 30.0), Sense::click());
                let response = response.on_hover_cursor(CursorIcon::PointingHand);
                if response.clicked() {
                    action = Some(Action::Open(i));
                }
                if world.is_netease() {
                    response.context_menu(|ui| {
                        ui.set_min_width(130.0);
                        if ui.button("刷新此歌单").clicked() {
                            action = Some(Action::RefreshPlaylist(i));
                            ui.close();
                        }
                    });
                }
                if response.hovered() && to != Some(i) {
                    ui.painter().rect_filled(row, 8.0 * scene.style(), soft(theme.ink, 0.06));
                }
                let near = (1.0 - (place - i as f32).abs()).clamp(0.0, 1.0) * strength;
                let color = soft(theme.ink, 0.65 + 0.35 * near);
                line(ui.painter(), row.left_center() + vec2(12.0, 0.0), &playlist.name, regular(13.5), color, side.width() - 24.0);
            }
        });
    });

    if !browse.switching() {
        heading(&painter, scene, &page, current);
        // 搜歌时在歌单内 / 网易云全站之间一键切换
        if world.is_netease() {
            let toggle = match &current.source {
                Source::Search(words) => Some(("搜网易云全站", Action::CloudSearch(words.clone()))),
                Source::Cloud(words) => Some(("切回歌单内", Action::Search(words.clone()))),
                Source::Playlist(_) => None,
            };
            if let Some((label, goal)) = toggle {
                let pill = Rect::from_center_size(pos2(page.play.x - 92.0, page.play.y), vec2(106.0, 32.0));
                let response = hit(ui, "cloud_toggle", pill);
                painter.rect_filled(pill, 16.0 * scene.style(), soft(theme.ink, if response.hovered() { 0.18 } else { 0.11 }));
                text(&painter, pill.center(), Align2::CENTER_CENTER, label, regular(12.5), theme.ink);
                if response.clicked() {
                    action = Some(goal);
                }
            }
        }
    }
    let ours = to.is_some() && player.playlist == to;
    if !current.songs.is_empty() {
        let response = hit(ui, "play all", Rect::from_center_size(page.play, vec2(48.0, 48.0)));
        if response.clicked() {
            action = if ours { Some(Action::Toggle) } else { play_from(scene, current, 0) };
        }
        let radius = if response.hovered() { 24.0 } else { 23.0 };
        let still = controls::Controls::new_still();
        let controls = if ours { &view.controls } else { &still };
        controls.play_button(&painter, page.play, radius, scene.style(), theme.play, theme.play_icon);
    }

    // 歌曲列表。每份列表各有一个滚动区，各自记住位置；只画看得见的行
    let songs = &current.songs;
    let scroll = ui
        .scope_builder(UiBuilder::new().max_rect(page.list), |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let area = egui::ScrollArea::vertical().id_salt(format!("{:?}", current.source)).auto_shrink(false);
            let output = area.show_viewport(ui, |ui, visible| {
                let top = ui.max_rect().top();
                ui.set_height(songs.len() as f32 * ROW);
                let mut row = |i: usize, song: usize, interactive: bool| {
                    let area = Rect::from_min_size(pos2(page.list.left(), top + i as f32 * ROW), vec2(page.list.width(), ROW));
                    let mut hovered = false;
                    if interactive {
                        let response = hit(ui, ("row", i), area);
                        let like = hit(ui, ("like", i), Rect::from_center_size(Row::heart(area), vec2(30.0, 30.0)));
                        let next = hit(ui, ("next", i), Rect::from_center_size(Row::next(area), vec2(30.0, 30.0))).on_hover_text("下一首播放");
                        hovered = response.hovered() || like.hovered() || next.hovered();
                        response.context_menu(|ui| {
                            ui.set_min_width(140.0);
                            for (name, goal) in [("下一首播放", Action::PlayNext(song)), ("加到队列最后", Action::PlayLater(song))] {
                                if ui.button(name).clicked() {
                                    action = Some(goal);
                                    ui.close();
                                }
                            }
                        });
                        if next.clicked() {
                            action = Some(Action::PlayNext(song));
                        } else if like.clicked() {
                            action = Some(Action::Like(song));
                        } else if response.clicked() {
                            action = play_from(scene, current, i);
                        }
                    }
                    let area = area.translate(vec2(0.0, browse.slide(song)));
                    if ui.clip_rect().intersects(area) {
                        Row { area, number: i + 1, song, hovered }.draw(ui.painter(), scene);
                    }
                };
                if browse.switching() {
                    // 共有的歌可能从看不见的地方滑进来，所以全部检查一遍
                    for (i, &song) in songs.iter().enumerate().filter(|(_, song)| browse.shared(**song)) {
                        row(i, song, false);
                    }
                } else {
                    let first = (visible.top() / ROW).floor().max(0.0) as usize;
                    let last = ((visible.bottom() / ROW).ceil().max(0.0) as usize).min(songs.len());
                    (first..last).for_each(|i| row(i, songs[i], true));
                }
            });
            output.state.clamped_offset().y
        })
        .inner;
    Shown { action, scroll }
}

/// 播放列表里的第几首。歌单内搜索跳回它所在的歌单播放；全站搜索直接组成临时队列播放
fn play_from(scene: &Scene, listing: &Listing, index: usize) -> Option<Action> {
    if let Some(playlist) = listing.playlist() {
        return Some(Action::Play(playlist, index));
    }
    if matches!(listing.source, Source::Cloud(_)) {
        return Some(Action::PlaySongs((*listing.songs).clone(), index));
    }
    let library = &scene.world.library;
    let song = *listing.songs.get(index)?;
    let home = scene.view.browse.home;
    if let Some(index) = library.playlists.get(home).and_then(|list| list.songs.iter().position(|&s| s == song)) {
        return Some(Action::Play(home, index));
    }
    let (id, index) = library.locate(song)?;
    Some(Action::Play(library.find(id)?, index))
}

/// 换列表时，只属于其中一边的头部和歌曲。只画不响应点击，模糊和淡化由着色器做
pub fn ghost(ui: &mut Ui, scene: &Scene, listing: &Listing) {
    let browse = &scene.view.browse;
    let page = Page::new(scene.g.panel.points(scene.g.dpi), scene.style());
    heading(ui.painter(), scene, &page, listing);
    let painter = ui.painter().with_clip_rect(page.list);
    let scroll = browse.scroll(listing);
    let first = (scroll / ROW).max(0.0) as usize;
    let count = (page.list.height() / ROW) as usize + 2;
    for (i, &song) in listing.songs.iter().enumerate().skip(first).take(count) {
        if !browse.shared(song) {
            let corner = page.list.min + vec2(0.0, i as f32 * ROW - scroll);
            let area = Rect::from_min_size(corner, vec2(page.list.width(), ROW));
            Row { area, number: i + 1, song, hovered: false }.draw(&painter, scene);
        }
    }
}

/// 像素风歌词：像字幕一样在草丛上，一个字一个字蹦出来。
/// 画在低分辨率的图上，由着色器放大成大像素；颜色也在那边上
pub fn pixel_words(ui: &mut Ui, scene: &Scene) {
    let (view, lyrics) = (scene.view, &scene.world.book.lyrics);
    let panel = scene.g.panel.points(scene.g.dpi);
    let painter = ui.painter();
    let width = panel.width() - 90.0;
    let center = panel.center().x;
    let (main, next) = (panel.bottom() - 64.0, panel.bottom() - 27.0);
    if let Some(notice) = lyrics.notice() {
        text(painter, pos2(center, main), Align2::CENTER_CENTER, notice, regular(24.0), Color32::WHITE);
        return;
    }
    let lines = lyrics.lines();
    let at = view.verse.target.floor().max(0.0) as usize;
    let show = |words: &str, y: f32, size: f32, alpha: f32, age: f32| {
        let words = if words.is_empty() { "♪" } else { words };
        let layout = |size: f32| painter.layout_no_wrap(words.to_string(), bold(size), Color32::WHITE);
        let mut galley = layout(size);
        let mut font = size;
        if galley.size().x > width {
            font = (size * width / galley.size().x).max(20.0); // 太长就缩小一点，再长只能截断
            galley = layout(font);
        }
        let left = center - galley.size().x.min(width) * 0.5;
        let mut x = left;
        for (i, c) in words.chars().enumerate() {
            let step = painter.layout_no_wrap(c.to_string(), bold(font), Color32::WHITE).size().x;
            if x + step > left + width + 1.0 {
                break;
            }
            // 每个字晚一点点出现，先跳起来再落下，一格一格地动
            let t = (age - i as f32 * 0.028) / 0.16;
            if t > 0.0 {
                let hop = if t < 1.0 { ((1.0 - t) * 4.0).ceil() * 2.0 } else { 0.0 };
                text(painter, pos2(x, y - hop), Align2::LEFT_CENTER, &c.to_string(), bold(font), Color32::WHITE.gamma_multiply(alpha));
            }
            x += step;
        }
    };
    if let Some(words) = lines.get(at) {
        show(words, main, 30.0, 1.0, view.verse_age);
    }
    if let Some(words) = lines.get(at + 1) {
        show(words, next, 22.0, 0.55, 9.0);
    }
}

/// 磨砂风歌词：整篇平滑滚动，正在唱的一句最清楚（外语歌自动在下方配中文翻译）
pub fn frosted_words(ui: &mut Ui, scene: &Scene) {
    let (view, theme, lyrics) = (scene.view, scene.theme, &scene.world.book.lyrics);
    let area = scene.g.verses();
    let panel = scene.g.panel.points(scene.g.dpi);
    let middle = panel.center().y + 36.0;
    let painter = ui.painter().with_clip_rect(Rect::from_x_y_ranges(area.x_range().expand(12.0), panel.y_range()));
    if let Some(notice) = lyrics.notice() {
        text(&painter, pos2(area.left(), middle), Align2::LEFT_CENTER, notice, bold(22.0), soft(theme.ink, 0.6));
        return;
    }
    let synced = matches!(lyrics, crate::lyrics::Lyrics::Synced(_));
    let blocks: Vec<_> = lyrics
        .paired_lines(scene.world.book.translation)
        .into_iter()
        .map(|(words, trans)| {
            let main = painter.layout(if words.is_empty() { "♪" } else { words }.to_string(), bold(25.0), Color32::PLACEHOLDER, area.width());
            let sub = trans.map(|t| painter.layout(t.to_string(), regular(15.5), Color32::PLACEHOLDER, area.width()));
            let height = main.size().y + sub.as_ref().map_or(0.0, |g| 4.0 + g.size().y);
            (main, sub, height)
        })
        .collect();
    // 每句（含翻译）高度不同，先算出各自块的中心
    let mut top = 0.0;
    let centers: Vec<f32> = blocks
        .iter()
        .map(|(_, _, height)| {
            let center = top + height * 0.5;
            top += height + 20.0;
            center
        })
        .collect();
    let Some(last) = centers.len().checked_sub(1) else { return };
    let verse = view.verse.value.clamp(0.0, last as f32);
    let (low, high) = (verse.floor() as usize, (verse.ceil() as usize).min(last));
    let focus = lerp(centers[low]..=centers[high], verse.fract());
    for (i, (main, sub, height)) in blocks.into_iter().enumerate() {
        let y = middle + centers[i] - focus;
        if y < panel.top() - 80.0 || y > panel.bottom() + 80.0 {
            continue;
        }
        let near = if synced { (1.0 - (i as f32 - verse).abs()).clamp(0.0, 1.0) } else { 0.6 };
        let x = area.left() + 6.0 * near;
        let top_y = y - height * 0.5;
        let main_h = main.size().y;
        painter.galley(pos2(x, top_y), main, soft(theme.ink, 0.34 + 0.66 * near));
        if let Some(sub) = sub {
            painter.galley(pos2(x, top_y + main_h + 4.0), sub, soft(theme.ink, 0.22 + 0.46 * near));
        }
    }
}

/// 正在播放页：左侧时间线，右侧歌名。封面在 `bar` 那层，保证过渡时始终清晰
pub fn now_playing(ui: &mut Ui, scene: &Scene) -> Option<Action> {
    let painter = ui.painter().clone();
    let (theme, style, player) = (scene.theme, scene.style(), &scene.world.player);
    let panel = scene.g.panel.points(scene.g.dpi);
    let switched = style_switch(ui, scene, panel.bottom());

    if let Some(song) = player.song(&scene.world.library) {
        // 像素风的歌名在封面右边；磨砂风封面居中，歌名靠左
        let at = panel.min + vec2(lerp(140.0..=30.0, style), 50.0);
        let width = panel.width() - 190.0 - lerp(140.0..=30.0, style);
        // 场景明暗多变，垫一层深色投影保证看得清
        for (offset, main, sub) in [(1.5, theme.shadow, theme.shadow), (0.0, theme.title, theme.title)] {
            line(&painter, at + vec2(offset, offset), &song.title, bold(32.0), main, width);
            line(&painter, at + vec2(offset, offset + 38.0), &song.artist, regular(16.0), sub, width);
        }
        if style > 0.0 {
            let at = pos2(panel.right() - 30.0, panel.top() + 52.0);
            text(&painter, at, Align2::RIGHT_CENTER, &player.remaining(), regular(40.0), soft(theme.ink, 0.85 * style));
        }
    }
    let side = Rect::from_min_max(pos2(0.0, TOP), pos2(panel.left(), panel.bottom() - 40.0));
    history(ui, scene, side).or(switched)
}

/// 像 Git 提交图一样的播放时间线：听过的在上，接下来的在下。
/// 插播的歌从主线岔出去，放完再接回来。可以滚动和拖动
fn history(ui: &mut Ui, scene: &Scene, side: Rect) -> Option<Action> {
    const STEP: f32 = 60.0;
    const LANE: f32 = 26.0;
    let mut action = None;
    let (theme, player, library) = (scene.theme, &scene.world.player, &scene.world.library);
    let graph = &scene.view.graph;
    let focus = graph.focus.value;
    let painter = ui.painter().with_clip_rect(side);
    let middle = side.center().y;
    let reach = side.height() * 0.5;

    // 空白处和节点上都能拖
    let drag = ui.interact(side, ui.scope_id().with("timeline"), Sense::drag());
    let wheel = if ui.rect_contains_pointer(side) { ui.input(|input| input.smooth_scroll_delta.y) } else { 0.0 };
    let pulled = drag.drag_delta().y + wheel;
    if pulled != 0.0 && !graph.nodes.is_empty() {
        action = Some(Action::Scroll(-pulled / STEP));
    }

    let spot = |at: f32, inserted: bool| pos2(LANE + if inserted { 22.0 } else { 0.0 }, middle + (at - focus) * STEP);
    // 离中心越远越淡，两端自然消失
    let fade = |y: f32| {
        let far = ((y - middle).abs() / reach).clamp(0.0, 1.0);
        1.0 - far.powi(3)
    };
    let around = (reach / STEP) as usize + 2;
    let last = (focus.max(0.0) as usize + around + 1).min(graph.nodes.len());
    let first = (focus.max(0.0) as usize).saturating_sub(around).min(last);

    let link = |a: Pos2, b: Pos2, color: Color32, strength: f32| {
        let y = (a.y + b.y) * 0.5;
        let stroke = Stroke::new(1.6, soft(color, strength * fade(y)));
        if a.x == b.x {
            painter.line_segment([a, b], stroke);
        } else {
            let bend = vec2(0.0, (b.y - a.y) * 0.55);
            painter.add(Shape::CubicBezier(CubicBezierShape::from_points_stroke([a, a + bend, b - bend, b], false, Color32::TRANSPARENT, stroke)));
        }
    };
    // 主线：跳过插播的歌，直接连到下一首
    let mut trunk = graph.nodes[..first].iter().rposition(|node| !node.inserted);
    for i in first..(last + 1).min(graph.nodes.len()) {
        let node = &graph.nodes[i];
        if !node.inserted {
            if let Some(from) = trunk {
                let strength = if i <= player.index { 0.28 } else { 0.55 };
                link(spot(graph.nodes[from].at, false), spot(node.at, false), theme.ink, strength);
            }
            trunk = Some(i);
        }
        // 分支：随着节点一起长出来
        if i > 0 {
            let before = &graph.nodes[i - 1];
            if node.inserted || before.inserted {
                let grown = if node.inserted { node.bloom } else { before.bloom };
                link(spot(before.at, before.inserted), spot(node.at, node.inserted), theme.accent, 0.9 * grown);
            }
        }
    }

    let nodes = graph.nodes[first..last].iter().enumerate().map(|(i, node)| (Some(first + i), node));
    for (index, node) in nodes.chain(graph.leaving.iter().map(|node| (None, node))) {
        let at = spot(node.at, node.inserted);
        let alpha = fade(at.y) * node.bloom;
        if alpha <= 0.02 {
            continue;
        }
        let song = &library.songs[node.song];
        let row = Rect::from_min_max(pos2(12.0, at.y - STEP * 0.5 + 3.0), pos2(side.right() - 12.0, at.y + STEP * 0.5 - 3.0));
        let mut hovered = false;
        let current = index == Some(player.index);
        // 时间线两端超出范围的部分不响应
        if let Some(index) = index.filter(|_| side.contains(at)) {
            let response = hit(ui, ("node", node.id), row.intersect(side));
            let cross = pos2(row.right() - 14.0, at.y);
            let remove = (!current).then(|| hit(ui, ("remove", node.id), Rect::from_center_size(cross, vec2(26.0, 30.0))));
            hovered = response.hovered() || remove.as_ref().is_some_and(|remove| remove.hovered());
            response.context_menu(|ui| {
                ui.set_min_width(140.0);
                let goals = [("下一首播放", Action::PlayNext(node.song)), ("从队列移除", Action::Remove(index))];
                for (name, goal) in goals.into_iter().filter(|(_, goal)| !current || !matches!(goal, Action::Remove(_))) {
                    if ui.button(name).clicked() {
                        action = Some(goal);
                        ui.close();
                    }
                }
            });
            if response.clicked() {
                action = Some(if current { Action::Home } else { Action::Jump(index) });
            }
            if let Some(remove) = remove.filter(|_| hovered) {
                let stroke = Stroke::new(1.5, soft(theme.ink, if remove.hovered() { 0.95 } else { 0.5 }));
                painter.line_segment([cross - vec2(3.5, 3.5), cross + vec2(3.5, 3.5)], stroke);
                painter.line_segment([cross + vec2(-3.5, 3.5), cross + vec2(3.5, -3.5)], stroke);
                if remove.on_hover_text("从队列移除").clicked() {
                    action = Some(Action::Remove(index));
                }
            }
        }
        let shade = (0.12 * node.glow).max(if hovered { 0.06 } else { 0.0 });
        painter.rect_filled(row, 9.0 * scene.style(), soft(theme.ink, shade * alpha));

        let past = index.is_some_and(|index| index < player.index);
        let color = blend(if node.inserted { theme.accent } else { theme.ink }, theme.accent, node.glow);
        let strength = (if past { 0.45 } else { 0.85 } + 0.5 * node.glow).min(1.0) * alpha;
        let grow = node.bloom * (2.0 - node.bloom); // 长出来时先快后慢
        if scene.style() < 0.5 {
            let size = ((6.0 + 4.0 * node.glow) * grow / 2.0).round() * 2.0;
            painter.rect_filled(Rect::from_center_size(at, vec2(size, size)), 0.0, soft(color, strength));
        } else {
            painter.circle_filled(at, 7.0 + 5.0 * node.glow, soft(theme.accent, 0.22 * node.glow * alpha));
            painter.circle_filled(at, (3.5 + 2.5 * node.glow) * grow, soft(color, strength));
        }

        let thumb = Rect::from_center_size(pos2(88.0, at.y), vec2(38.0, 38.0) * (0.6 + 0.4 * grow));
        song_art(&painter, scene, node.song, thumb, 6.0, alpha);
        let next = index == Some(player.index + 1);
        let note = match () {
            _ if current && player.playing => "正在播放".to_string(),
            _ if current => "已暂停".to_string(),
            _ if next && node.inserted => format!("下一首，插播 · {}", song.artist),
            _ if next && player.mode == Mode::LoopOne => format!("单曲循环中 · {}", song.artist),
            _ if next => format!("下一首 · {}", song.artist),
            _ if node.inserted => format!("插播 · {}", song.artist),
            _ => song.artist.clone(),
        };
        let (x, width) = (116.0, side.right() - 116.0 - if hovered && !current { 42.0 } else { 20.0 });
        line(&painter, pos2(x, at.y - 9.0), &song.title, regular(13.5), soft(theme.ink, alpha), width);
        line(&painter, pos2(x, at.y + 10.0), &note, regular(12.0), soft(theme.ink, 0.65 * alpha), width);
    }

    // 滑远了，给一个回去的按钮
    if graph.away && (focus - player.index as f32).abs() > 1.5 {
        let area = Rect::from_center_size(pos2(side.center().x, side.bottom() - 20.0), vec2(124.0, 30.0));
        let response = hit(ui, "home", area);
        ui.painter().rect_filled(area, 15.0 * scene.style(), soft(theme.ink, if response.hovered() { 1.0 } else { 0.88 }));
        text(ui.painter(), area.center(), Align2::CENTER_CENTER, "回到正在播放", regular(12.5), theme.button_icon_on_ink());
        if response.clicked() {
            action = Some(Action::Home);
        }
    }
    action
}

/// 解码内嵌的圆角像素猫图标，画在无边框顶栏左上角
fn app_icon_image() -> &'static ColorImage {
    static IMAGE: OnceLock<ColorImage> = OnceLock::new();
    IMAGE.get_or_init(|| {
        let img = image::load_from_memory(include_bytes!("../assets/app-icon.png"))
            .expect("内嵌应用图标有效")
            .to_rgba8();
        let (w, h) = img.dimensions();
        ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw())
    })
}

/// 无边框窗口的顶部一体化栏：左侧迷你像素猫图标 + 标题，右侧最小化 / 最大化 / 关闭
fn window_bar(ui: &Ui, scene: &Scene) -> Option<Action> {
    let mut action = None;
    let (theme, style) = (scene.theme, scene.style());
    let painter = ui.painter();
    let width = scene.g.window[0] / scene.g.dpi;
    let mid_y = TOP * 0.5;
    let icon_rect = Rect::from_center_size(pos2(22.0, mid_y), vec2(18.0, 18.0));
    let icon_id = texture(painter, "tuns_app_icon".into(), false, app_icon_image());
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    painter.image(icon_id, icon_rect, uv, Color32::WHITE);
    text(painter, pos2(36.0, mid_y), Align2::LEFT_CENTER, "Tuns", regular(12.0), soft(theme.ink, 0.62));

    let buttons = [(Action::Minimize, "win_min"), (Action::Maximize, "win_max"), (Action::Close, "win_close")];
    let left = width - WIN_BTN * 3.0;
    let weight = lerp(1.6..=1.35, style);
    for (i, (goal, id)) in buttons.into_iter().enumerate() {
        let x = left + i as f32 * WIN_BTN;
        let area = Rect::from_min_size(pos2(x, 0.0), vec2(WIN_BTN, TOP));
        let response = hit(ui, id, area);
        let close = goal == Action::Close;
        if response.hovered() {
            let pill = area.shrink2(vec2(3.0, 4.0));
            let fill = if close { Color32::from_rgba_unmultiplied(220, 62, 68, 225) } else { soft(theme.ink, 0.11) };
            painter.rect_filled(pill, 6.0 * style, fill);
        }
        let ink = if close && response.hovered() {
            Color32::WHITE
        } else {
            soft(theme.ink, if response.hovered() { 0.98 } else { 0.68 })
        };
        let stroke = Stroke::new(weight, ink);
        let c = pos2(area.center().x.round(), area.center().y.round());
        match goal {
            Action::Minimize => {
                painter.line_segment([c - vec2(4.5, 0.0), c + vec2(4.5, 0.0)], stroke);
            }
            Action::Maximize => {
                if scene.view.maximized {
                    let front = Rect::from_center_size(c + vec2(-1.0, 1.0), vec2(7.0, 7.0));
                    painter.rect_stroke(front, 1.0 * style, stroke, egui::StrokeKind::Middle);
                    let back = Rect::from_center_size(c + vec2(1.0, -1.0), vec2(7.0, 7.0));
                    painter.line_segment([pos2(back.left(), back.top()), pos2(back.right(), back.top())], stroke);
                    painter.line_segment([pos2(back.right(), back.top()), pos2(back.right(), back.bottom())], stroke);
                } else {
                    let box_rect = Rect::from_center_size(c, vec2(8.5, 8.5));
                    painter.rect_stroke(box_rect, 1.2 * style, stroke, egui::StrokeKind::Middle);
                }
            }
            Action::Close => {
                painter.line_segment([c - vec2(4.0, 4.0), c + vec2(4.0, 4.0)], stroke);
                painter.line_segment([c + vec2(-4.0, 4.0), c + vec2(4.0, -4.0)], stroke);
            }
            _ => {}
        }
        if response.clicked() {
            action = Some(goal);
        }
    }
    action
}

/// 底部播放条，两页共用；展开时，小封面从这里长成大封面
pub fn bar(ui: &mut Ui, scene: &Scene) -> Option<Action> {
    let mut action = window_bar(ui, scene);
    let Scene { world, view, g, theme, .. } = scene;
    let (player, theme, style, k) = (&world.player, *theme, scene.style(), view.expand.value);
    let painter = ui.painter().clone();
    let bar = g.bar.points(g.dpi);
    let y = bar.center().y;

    if style > 0.0 {
        frosted_wave(&painter, scene);
    }
    if let (Some(index), Some(song)) = (player.current(), player.song(&world.library)) {
        let left = bar.left() + 82.0;
        line(&painter, pos2(left, y - 10.0), &song.title, regular(14.5), theme.bar, 142.0);
        let subtitle = if player.buffering {
            format!("缓冲中… · {}", song.artist)
        } else if player.trial {
            format!("试听 · {}", song.artist)
        } else {
            song.artist.clone()
        };
        line(&painter, pos2(left, y + 11.0), &subtitle, regular(12.5), theme.bar_soft, 142.0);
        let at = pos2(bar.left() + 244.0, y);
        if hit(ui, "like", Rect::from_center_size(at, vec2(32.0, 32.0))).clicked() {
            action = Some(Action::Like(index));
        }
        let color = if song.liked { blend(theme.bar_soft, theme.accent, style) } else { soft(theme.bar, 0.6) };
        view.controls.heart(&painter, at, song.liked, style, color);
        artwork(ui, scene, index, k);
    } else {
        text(&painter, pos2(bar.left() + 24.0, y), Align2::LEFT_CENTER, "还没有在播放", regular(14.5), theme.bar);
    }
    if hit(ui, "thumb", g.thumb()).clicked() {
        action = Some(Action::Expand(!view.expanded()));
    }

    let x = bar.left() + 334.0;
    for (name, side, tap) in [("previous", -1.0, Action::Previous), ("next", 1.0, Action::Next)] {
        let at = pos2(x + 48.0 * side, y);
        let response = hit(ui, name, Rect::from_center_size(at, vec2(36.0, 36.0)));
        if response.clicked() {
            action = Some(tap);
        }
        if response.hovered() {
            painter.rect_filled(Rect::from_center_size(at, vec2(34.0, 34.0)), 17.0 * style, soft(theme.bar, 0.10));
        }
        view.controls.skip_button(&painter, at, side, style, theme.bar);
    }
    let at = pos2(x, y);
    let response = hit(ui, "toggle", Rect::from_center_size(at, vec2(46.0, 46.0)));
    if response.clicked() {
        action = Some(Action::Toggle);
    }
    let radius = if response.hovered() { 23.0 } else { 22.0 };
    view.controls.play_button(&painter, at, radius, style, theme.button, theme.button_icon);

    // 音量控制：点击弹出竖向滑块，右键静音，图标上滚轮直接微调
    if let Some(vol_action) = volume_button(ui, scene, pos2(bar.right() - 110.0, y)) {
        action = Some(vol_action);
    }

    // 歌词开关：打开时是实心的；右键可开关双语翻译
    let on = world.book.enabled;
    let at = pos2(bar.right() - 72.0, y);
    let area = Rect::from_center_size(at, vec2(30.0, 30.0));
    let about = if on { "关闭歌词（右键开关中文翻译）" } else { "打开歌词（优先网易云双语同步歌词）" };
    let lrc_resp = hit(ui, "lyrics", area).on_hover_text(about);
    if lrc_resp.clicked() {
        action = Some(Action::Lyrics(!on));
    }
    lrc_resp.context_menu(|ui| {
        ui.set_min_width(136.0);
        if ui.button(format!("双语翻译：{}", if world.book.translation { "开" } else { "关" })).clicked() {
            action = Some(Action::Translation(!world.book.translation));
            ui.close();
        }
    });
    let filled = view.words.value;
    painter.rect_filled(area.shrink(1.0), 8.0 * style, soft(theme.bar, 0.92 * filled));
    if filled < 1.0 {
        painter.rect_stroke(area.shrink(1.0), 8.0 * style, Stroke::new(1.6, soft(theme.bar, 0.6 * (1.0 - filled))), egui::StrokeKind::Inside);
    }
    text(&painter, at, Align2::CENTER_CENTER, "词", bold(14.0), blend(theme.bar, theme.button_icon, filled));

    // 播放模式：点一下换下一种
    let at = pos2(x + 94.0, y);
    let mode = player.mode;
    let tip = format!("{}，点击换成{}", mode.name(), mode.following().name());
    let response = hit(ui, "mode", Rect::from_center_size(at, vec2(36.0, 36.0))).on_hover_text(tip);
    if response.hovered() {
        painter.rect_filled(Rect::from_center_size(at, vec2(34.0, 34.0)), 17.0 * style, soft(theme.bar, 0.10));
    }
    if response.clicked() {
        action = Some(Action::Mode(mode.following()));
    }
    view.controls.mode_button(&painter, at, style, soft(theme.bar, if mode == Mode::List { 0.7 } else { 1.0 }));

    // 展开箭头：随过渡翻转
    let at = pos2(bar.right() - 30.0, y);
    if hit(ui, "expand", Rect::from_center_size(at, vec2(36.0, 36.0))).clicked() {
        action = Some(Action::Expand(!view.expanded()));
    }
    let tip = 4.0 * (k * 2.0 - 1.0);
    let points = vec![at + vec2(-7.0, -tip), at + vec2(0.0, tip), at + vec2(7.0, -tip)];
    painter.add(Shape::line(points, Stroke::new(2.0, theme.bar)));

    // 顶部轻提示（如 VIP 试听片段、无版权自动跳过、音质切换）
    if let Some((text_msg, left)) = &world.notice {
        let alpha = (*left / 0.4).clamp(0.0, 1.0);
        let center_x = g.window[0] / g.dpi * 0.5;
        let galley = painter.layout_no_wrap(text_msg.clone(), regular(12.5), theme.button_icon_on_ink());
        let pill = Rect::from_center_size(pos2(center_x, TOP * 0.5), galley.size() + vec2(22.0, 10.0));
        painter.rect_filled(pill, 12.0 * style, soft(theme.ink, 0.88 * alpha));
        painter.galley(pill.center() - galley.size() * 0.5, galley, soft(theme.button_icon_on_ink(), alpha));
    }
    action
}

/// 正在播放的封面。换歌时新旧交叠，暂停时稍微缩小
fn artwork(ui: &Ui, scene: &Scene, song: usize, k: f32) {
    let Scene { world, view, g, theme, .. } = scene;
    let painter = ui.painter();
    let style = scene.style();
    let draw = |song: usize, area: Rect, radius: f32, alpha: f32, big: bool| {
        let library = &world.library;
        let cover = world.covers.song(library, song);
        let big = if big && style > 0.0 { world.covers.big(library, song) } else { None };
        let art = Art { key: &library.songs[song].cover(), cover: cover.as_deref(), big: big.as_deref() };
        art.draw(painter, *theme, area, radius, style, alpha);
    };
    draw(song, g.thumb(), 7.0, 1.0, false);
    if k <= 0.0 {
        return;
    }
    let swell = 0.90 + 0.10 * view.controls.icon.value;
    let (area, radius) = g.hero(k, style, view.words.value, swell);
    if style > 0.0 {
        shadow(painter, area, radius, k * style);
    }
    if style < 1.0 {
        painter.rect_filled(area.translate(vec2(4.0, 4.0) * k), 0.0, soft(theme.shadow, 1.0 - style));
    }
    let fresh = view.cover.value;
    if fresh < 1.0 && let Some(last) = view.last_song {
        draw(last, area, radius, 1.0, true);
        draw(song, area, radius, fresh, true);
    } else {
        draw(song, area, radius, 1.0, true);
    }
}

/// 磨砂风的波形：圆头细柱和发光的圆点。位置和像素版完全一致，拖动手感不变
fn frosted_wave(painter: &Painter, scene: &Scene) {
    let Scene { world, view, g, theme, .. } = scene;
    let (player, alpha) = (&world.player, scene.style());
    let unit = g.wave_scale / g.dpi;
    let corner = pos2(g.wave.x, g.wave.y) / g.dpi;
    let point = |x: f32, y: f32| corner + vec2(x, y) * unit;
    let head = timeline::x_at(view.progress);
    let middle = timeline::BASE as f32 - timeline::TALLEST * 0.5 + 1.0;

    for (i, &loudness) in player.waveform.iter().enumerate() {
        let x = (timeline::LEFT + i as i32 * timeline::STEP) as f32 + 1.5;
        let distance = (x - head).abs();
        // 播放头经过的地方轻轻鼓起来
        let lift = if player.playing { 0.12 * (scene.beat * 6.0 + i as f32 * 0.9).sin() * (-distance / 22.0).exp() } else { 0.0 };
        let room = ((distance - 5.0 - view.grip * 2.0) / 9.0).clamp(0.12, 1.0);
        let height = (timeline::TALLEST * 0.92 * (loudness + lift) * room).max(2.0);
        let hovered = !view.dragging && view.hover.is_some_and(|hover| (hover - x).abs() <= timeline::STEP as f32 * 0.5);
        let color = if hovered { theme.ink } else if x <= head { theme.accent } else { soft(theme.ink, 0.22) };
        let bar = Rect::from_center_size(point(x, middle), vec2(3.2, height * unit));
        painter.rect_filled(bar, 1.6, soft(color, alpha));
    }
    let at = point(head, middle);
    let radius = 6.0 + 3.0 * view.grip;
    painter.circle_filled(at, radius + 6.0, soft(theme.accent, 0.18 * alpha));
    painter.circle_filled(at, radius, soft(theme.accent, alpha));
    if view.label_shown(player) {
        text(painter, at - vec2(0.0, 25.0), Align2::CENTER_CENTER, &player.elapsed(), regular(11.5), soft(theme.ink, 0.9 * alpha));
    }
}

/// 点了某个操作后，对应的按钮要播放哪个动画
pub fn tap(action: &Action) -> Option<Tap> {
    match action {
        Action::Toggle => Some(Tap::Toggle),
        Action::Previous => Some(Tap::Previous),
        Action::Next => Some(Tap::Next),
        Action::Like(_) => Some(Tap::Like),
        _ => None,
    }
}

/// 刷新歌单小图标（一段圆弧加箭头）
fn refresh_icon(painter: &Painter, center: Pos2, color: Color32) {
    let r = 5.5;
    let stroke = Stroke::new(1.5, color);
    let pts: Vec<Pos2> = (0..=10)
        .map(|i| {
            let a = -0.35 + (i as f32 / 10.0) * std::f32::consts::TAU * 0.78;
            center + vec2(a.cos() * r, a.sin() * r)
        })
        .collect();
    painter.add(Shape::line(pts, stroke));
    let tip = center + vec2(r * (-0.35f32).cos(), r * (-0.35f32).sin());
    painter.add(Shape::line(vec![tip + vec2(-3.5, -1.5), tip, tip + vec2(0.5, -4.0)], stroke));
}

/// 底部播放条的音量图标与向上弹出的竖向滑块
fn volume_button(ui: &mut Ui, scene: &Scene, at: Pos2) -> Option<Action> {
    let mut action = None;
    let (world, theme, style) = (scene.world, scene.theme, scene.style());
    let eff = world.effective_volume();
    let area = Rect::from_center_size(at, vec2(34.0, 34.0));
    let tip = if world.muted || eff <= 0.001 {
        "已静音（点击调音量 / 右键恢复 / 滚轮微调）".into()
    } else {
        format!("音量 {}%（点击调音量 / 右键静音 / 滚轮微调）", (eff * 100.0).round() as i32)
    };
    let response = hit(ui, "volume_btn", area).on_hover_text(tip);
    if response.hovered() {
        ui.painter().rect_filled(area, 17.0 * style, soft(theme.bar, 0.10));
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        if wheel.abs() > 1.0 {
            let step = if wheel > 0.0 { 0.05 } else { -0.05 };
            action = Some(Action::Volume((world.volume + step).clamp(0.0, 1.0)));
        }
    }
    if response.secondary_clicked() {
        action = Some(Action::ToggleMute);
    }
    speaker_icon(ui.painter(), at, eff, world.muted, soft(theme.bar, 0.85));

    egui::Popup::from_toggle_button_response(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(egui::RectAlign::TOP)
        .gap(10.0)
        .show(|ui| {
            ui.set_width(58.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new(format!("{}%", (eff * 100.0).round() as i32)).size(11.5));
                let (track_area, track_resp) = ui.allocate_exact_size(vec2(28.0, 108.0), Sense::click_and_drag());
                let p = ui.painter();
                let bar_w = 6.0;
                let track = Rect::from_center_size(track_area.center(), vec2(bar_w, 96.0));
                p.rect_filled(track, 3.0 * style, soft(theme.ink, 0.18));
                let fill_h = track.height() * eff;
                let filled = Rect::from_min_max(pos2(track.left(), track.bottom() - fill_h), track.max);
                p.rect_filled(filled, 3.0 * style, theme.accent);
                let knob = pos2(track.center().x, track.bottom() - fill_h);
                if style < 0.5 {
                    p.rect_filled(Rect::from_center_size(knob, vec2(10.0, 10.0)), 0.0, theme.ink);
                } else {
                    p.circle_filled(knob, 6.0, theme.ink);
                }
                if (track_resp.clicked() || track_resp.dragged())
                    && let Some(pos) = track_resp.interact_pointer_pos()
                {
                    let v = ((track.bottom() - pos.y) / track.height()).clamp(0.0, 1.0);
                    action = Some(Action::Volume(v));
                }
                let mute_label = if world.muted || eff <= 0.001 { "恢复" } else { "静音" };
                if ui.small_button(mute_label).clicked() {
                    action = Some(Action::ToggleMute);
                }
            });
        });
    action
}

fn speaker_icon(painter: &Painter, c: Pos2, level: f32, muted: bool, color: Color32) {
    // 喇叭主体
    let body = vec![
        c + vec2(-7.5, -2.5),
        c + vec2(-4.0, -2.5),
        c + vec2(0.0, -6.0),
        c + vec2(0.0, 6.0),
        c + vec2(-4.0, 2.5),
        c + vec2(-7.5, 2.5),
    ];
    painter.add(Shape::convex_polygon(body, color, Stroke::NONE));
    let stroke = Stroke::new(1.5, color);
    if muted || level <= 0.001 {
        painter.line_segment([c + vec2(3.0, -3.0), c + vec2(8.0, 3.0)], stroke);
        painter.line_segment([c + vec2(3.0, 3.0), c + vec2(8.0, -3.0)], stroke);
    } else {
        // 小声波弧
        painter.add(Shape::line(vec![c + vec2(3.0, -3.0), c + vec2(4.4, 0.0), c + vec2(3.0, 3.0)], stroke));
        if level > 0.45 {
            painter.add(Shape::line(vec![c + vec2(6.0, -5.2), c + vec2(7.8, 0.0), c + vec2(6.0, 5.2)], stroke));
        }
    }
}

/// 正在播放的小跳动柱
fn equalizer(painter: &Painter, at: Pos2, time: f32, playing: bool, color: Color32) {
    for i in 0..3 {
        let wave = ((time * (5.0 + i as f32 * 1.3)).floor() * 1.9 + i as f32 * 2.1).sin().abs();
        let height = if playing { 3.0 + (wave * 4.0).round() * 2.0 } else { 3.0 };
        let left = at.x + i as f32 * 4.5;
        painter.rect_filled(Rect::from_min_max(pos2(left, at.y + 6.0 - height), pos2(left + 3.0, at.y + 6.0)), 0.0, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, RawInput};

    /// 不开窗口，在 (x, y) 点一下，看界面返回什么操作
    fn click(x: f32, y: f32, mut show: impl FnMut(&mut Ui) -> Option<Action>) -> Option<Action> {
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts());
        let at = pos2(x, y);
        let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let mut action = None;
        // 第一帧只让 egui 知道各个控件在哪，之后才按下、松开
        for events in [vec![], vec![Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1180.0, 760.0));
            let input = RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| action = show(ui).or(action.take()));
            output.textures_delta.clear();
        }
        action
    }

    /// 两种风格都要能点，所以每个测试都跑两遍
    fn in_both_styles(k: f32, check: impl Fn(&Scene)) {
        for style in [0.0, 1.0] {
            let world = World::demo();
            let mut view = View::new();
            view.tick(&world, 0.016);
            (view.style.value, view.style.target) = (style, style);
            (view.expand.value, view.expand.target) = (k, k);
            let theme = Theme::new(&view.params, style);
            check(&Scene { world: &world, view: &view, g: Geometry::new(1180, 760, 1.0, k), theme, beat: 0.0 });
        }
    }

    /// 菜单和提示的文字，在任何配色和风格下都要看得清
    #[test]
    fn menus_are_readable_in_every_palette() {
        let light = |c: Color32| {
            let linear = |v: u8| (v as f32 / 255.0).powf(2.2);
            0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
        };
        let contrast = |a: Color32, b: Color32| {
            let (a, b) = (light(a), light(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        let world = World::demo();
        let mut looks: Vec<Params> = crate::mood::MOODS.iter().map(|mood| mood.params).collect();
        for song in 0..world.library.songs.len() {
            let look = world.covers.song(&world.library, song).unwrap().look.clone();
            looks.push(Params { panel: look.panel, ink: look.ink, palette: look.palette, ..looks[0] });
        }
        for params in &looks {
            for style in [0.0, 1.0] {
                let ctx = egui::Context::default();
                dress(&ctx, Theme::new(params, style), style);
                let visuals = ctx.global_style().visuals.clone();
                let words = visuals.override_text_color.unwrap();
                assert!(contrast(words, visuals.window_fill) > 7.0);
                assert!(contrast(words, visuals.widgets.hovered.weak_bg_fill) > 4.5);
            }
        }
    }

    #[test]
    fn library_page_buttons() {
        in_both_styles(0.0, |scene| {
            let page = Page::new(scene.g.panel.points(1.0), scene.style());
            let at = |x: f32, y: f32| click(x, y, |ui| library(ui, scene).action);
            let row = page.list.top() + 2.5 * ROW;
            assert_eq!(at(700.0, 60.0), Some(Action::Expand(true)));
            assert_eq!(at(700.0, row), Some(Action::Play(0, 2)));
            assert_eq!(at(page.list.right() - 72.0, row), Some(Action::Like(2)));
            assert_eq!(at(page.list.right() - 106.0, row), Some(Action::PlayNext(2)));
            assert_eq!(at(page.play.x, page.play.y), Some(Action::Toggle));
            assert_eq!(at(60.0, 112.0 + 32.0 + 15.0), Some(Action::Open(1)));
            let bottom = scene.g.panel.y + scene.g.panel.h - 17.0;
            assert_eq!(at(60.0, bottom), Some(Action::Frosted(false)));
            assert_eq!(at(150.0, bottom), Some(Action::Frosted(true)));
            assert_eq!(at(60.0, 400.0), None);
            assert_eq!(at(60.0, bottom - 40.0), Some(Action::ConnectNetease)); // 演示模式底部可切回网易云登录
        });
    }

    #[test]
    fn bar_buttons() {
        for (k, opens) in [(0.0, true), (1.0, false)] {
            in_both_styles(k, |scene| {
                let bar_area = scene.g.bar;
                let at = |x: f32| click(bar_area.x + x, bar_area.y + bar_area.h * 0.5, |ui| bar(ui, scene));
                assert_eq!(at(42.0), Some(Action::Expand(opens)));
                assert_eq!(at(244.0), Some(Action::Like(1)));
                assert_eq!(at(286.0), Some(Action::Previous));
                assert_eq!(at(334.0), Some(Action::Toggle));
                assert_eq!(at(382.0), Some(Action::Next));
                assert_eq!(at(428.0), Some(Action::Mode(Mode::LoopAll)));
                assert_eq!(at(bar_area.w - 30.0), Some(Action::Expand(opens)));
                assert_eq!(at(bar_area.w - 72.0), Some(Action::Lyrics(true)));
                let w = scene.g.window[0];
                assert_eq!(click(w - WIN_BTN * 2.5, TOP * 0.5, |ui| bar(ui, scene)), Some(Action::Minimize));
                assert_eq!(click(w - WIN_BTN * 1.5, TOP * 0.5, |ui| bar(ui, scene)), Some(Action::Maximize));
                assert_eq!(click(w - WIN_BTN * 0.5, TOP * 0.5, |ui| bar(ui, scene)), Some(Action::Close));
            });
        }
    }

    #[test]
    fn timeline_nodes_play_songs() {
        in_both_styles(1.0, |scene| {
            let middle = (TOP + scene.g.panel.y + scene.g.panel.h - 40.0) * 0.5;
            let at = |y: f32| click(100.0, y, |ui| now_playing(ui, scene));
            assert_eq!(at(middle + 60.0), Some(Action::Jump(2)));
            assert_eq!(at(middle - 60.0), Some(Action::Jump(0)));
            assert_eq!(at(middle), Some(Action::Home));
            let cross = scene.g.panel.x - 12.0 - 14.0;
            assert_eq!(click(cross, middle + 60.0, |ui| now_playing(ui, scene)), Some(Action::Remove(2)));
        });
    }

    #[test]
    fn timeline_can_be_scrolled_and_dragged() {
        in_both_styles(1.0, |scene| {
            let ctx = egui::Context::default();
            ctx.set_fonts(fonts());
            let run = |events: Vec<Event>| {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1180.0, 760.0));
                let mut action = None;
                let input = RawInput { screen_rect: Some(screen), events, ..Default::default() };
                let mut output = ctx.run_ui(input, |ui| action = now_playing(ui, scene).or(action.take()));
                output.textures_delta.clear();
                action
            };
            let button = |pos: Pos2, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let (from, to) = (pos2(150.0, 380.0), pos2(150.0, 320.0));
            run(vec![]);
            run(vec![Event::PointerMoved(from)]);
            run(vec![button(from, true)]);
            let dragged = [pos2(150.0, 350.0), to].into_iter().filter_map(|at| run(vec![Event::PointerMoved(at)])).collect::<Vec<_>>();
            assert!(dragged.iter().any(|action| matches!(action, Action::Scroll(by) if *by > 0.0)), "{dragged:?}");
            run(vec![button(to, false)]);
            let wheel = Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -120.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Modifiers::NONE };
            let mut wheeled = vec![run(vec![wheel])];
            (0..5).for_each(|_| wheeled.push(run(vec![])));
            assert!(wheeled.iter().flatten().any(|action| matches!(action, Action::Scroll(by) if *by > 0.0)), "{wheeled:?}");
        });
    }

    #[test]
    fn typing_in_the_search_box_filters_songs() {
        in_both_styles(0.0, |scene| {
            let ctx = egui::Context::default();
            ctx.set_fonts(fonts());
            let at = pos2(90.0, 58.0);
            let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let mut action = None;
            for events in [vec![], vec![Event::PointerMoved(at)], vec![button(true)], vec![button(false)], vec![Event::Text("灯塔".into())]] {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1180.0, 760.0));
                let input = RawInput { screen_rect: Some(screen), events, focused: true, ..Default::default() };
                let mut output = ctx.run_ui(input, |ui| action = library(ui, scene).action.or(action.take()));
                output.textures_delta.clear();
            }
            assert!(typing(&ctx));
            assert_eq!(action, Some(Action::Search("灯塔".into())));
        });
    }

    #[test]
    fn songs_found_by_search_play_in_their_playlist() {
        let world = World::demo();
        let mut view = View::new();
        view.tick(&world, 0.016);
        view.browse.search(&world.library, "编译".into());
        (0..200).for_each(|_| view.tick(&world, 0.016));
        let theme = Theme::new(&view.params, 0.0);
        let scene = Scene { world: &world, view: &view, g: Geometry::new(1180, 760, 1.0, 0.0), theme, beat: 0.0 };
        let page = Page::new(scene.g.panel.points(1.0), 0.0);
        let clicked = click(700.0, page.list.top() + 20.0, |ui| library(ui, &scene).action);
        assert_eq!(clicked, Some(Action::Play(1, 1)));
    }

    /// 空歌单的各种登录状态下，都要有合适的引导按钮且各层绘制不崩溃
    #[test]
    fn empty_library_offers_demo_entry() {
        let qr = QrMatrix::from_url("https://music.163.com/login?codekey=test").unwrap();
        let cases = [
            (Link::Connecting, Some(Action::Demo)),
            (Link::QrReady(qr), Some(Action::RetryQr)),
            (Link::Error("x".into()), Some(Action::RetryQr)),
        ];
        for (link, expected) in cases {
            let mut world = World::idle();
            world.link = link.clone();
            let mut view = View::new();
            view.tick(&world, 0.016);
            let theme = Theme::new(&view.params, 0.0);
            let scene = Scene { world: &world, view: &view, g: Geometry::new(1180, 760, 1.0, 0.0), theme, beat: 0.0 };
            let page = Page::new(scene.g.panel.points(1.0), 0.0);
            let found = (0..32).find_map(|i| {
                let y = page.list.top() + 30.0 + i as f32 * 10.0;
                click(page.list.center().x - 60.0, y, |ui| library(ui, &scene).action)
                    .or_else(|| click(page.list.center().x, y, |ui| library(ui, &scene).action))
            });
            assert_eq!(found, expected, "{link:?}");
            assert_eq!(click(700.0, 500.0, |ui| now_playing(ui, &scene)), None);
            assert_eq!(click(346.0, 704.0, |ui| bar(ui, &scene)), Some(Action::Toggle));
        }
    }

    #[test]
    fn volume_popup_toggles_and_closes_outside() {
        let world = World::demo();
        let mut view = View::new();
        view.tick(&world, 0.016);
        let theme = Theme::new(&view.params, 1.0);
        let scene = Scene { world: &world, view: &view, g: Geometry::new(1180, 760, 1.0, 0.0), theme, beat: 0.0 };
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts());
        let run = |events: Vec<Event>| {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1180.0, 760.0));
            let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                let _ = bar(ui, &scene);
            });
            output.textures_delta.clear();
        };
        let click_at = |at: Pos2| {
            let btn = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            run(vec![Event::PointerMoved(at)]);
            run(vec![btn(true)]);
            run(vec![btn(false)]);
            run(vec![]);
        };
        let speaker = pos2(scene.g.bar.x + scene.g.bar.w - 110.0, scene.g.bar.y + scene.g.bar.h * 0.5);
        run(vec![]);
        assert!(!egui::Popup::is_any_open(&ctx));
        click_at(speaker);
        assert!(egui::Popup::is_any_open(&ctx));
        click_at(pos2(300.0, 300.0));
        assert!(!egui::Popup::is_any_open(&ctx));
    }
}
