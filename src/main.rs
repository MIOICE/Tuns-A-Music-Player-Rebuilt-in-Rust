#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Tuns：Windows 网易云音乐播放器，像素和磨砂两种风格
//!
//! 操作：点横幅或播放条右侧的箭头展开“正在播放”，Esc 返回；
//! 拖动底部波形跳转，空格播放/暂停，← → 快退/快进 5 秒，- / = 调音量，
//! S 切换风格，L 开关歌词，M 换播放模式，Ctrl+F 搜索（回车搜全站），F5 刷新歌单，
//! 1~5 或 ↑ ↓ 切换氛围（换歌后恢复为跟随封面）
//!
//! 默认连接网易云（应用内扫码登录）；`--demo` 用离线演示数据；`--shots` 只存截图

mod browse;
mod controls;
mod covers;
mod digits;
mod engine;
mod geometry;
mod graph;
mod layers;
mod library;
mod local;
mod lyrics;
mod mood;
mod motion;
mod netease;
mod overlay;
mod player;
mod renderer;
mod settings;
mod shots;
mod system;
mod timeline;
mod ui;
mod view;
mod world;

use geometry::{Geometry, TOP, WIN_BTN};
use layers::{Inputs, Outcome};
use mood::MOODS;
use renderer::Renderer;
use settings::Settings;
use souvlaki::{MediaControlEvent, SeekDirection};
use std::{sync::Arc, time::{Duration, Instant}};
use system::{SystemBridge, SystemEvent};
use ui::Action;
use view::View;
use world::World;
use wgpu::{CurrentSurfaceTexture, Instance, InstanceDescriptor, RequestAdapterOptions, Surface, SurfaceConfiguration};
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::{Key, NamedKey},
    window::{CursorIcon, Icon, ResizeDirection, Window, WindowId},
};

const IDLE_FRAME: Duration = Duration::from_millis(83); // 场景按 12 帧/秒跳动，平时画这么多就够，省电
const RAIN_FRAME: Duration = Duration::from_millis(33); // 雨丝要快一些
const FAST_FRAME: Duration = Duration::from_millis(8); // 过渡和拖动时跟上屏幕刷新率
const RESIZE_EDGE: f32 = 6.0; // 无边框窗口四周可拖动缩放的边缘宽度（逻辑像素）

fn main() {
    set_app_user_model_id();
    if std::env::args().any(|arg| arg == "--shots") {
        shots::save_all("shots");
        return;
    }
    settings::log_crashes();
    let demo = std::env::args().any(|arg| arg == "--demo");
    let settings = if demo { Settings::default() } else { Settings::load() };
    let mut world = if demo { World::demo() } else { World::netease(&settings) };
    world.book.enabled = settings.lyrics;
    world.book.translation = settings.translation;
    world.player.mode = settings.mode;
    let event_loop = EventLoop::<SystemEvent>::with_user_event().build().expect("无法创建事件循环");
    let proxy = event_loop.create_proxy();
    system::install_tray_hooks(proxy.clone());
    event_loop.run_app(&mut App::new(world, settings, demo, proxy)).expect("程序异常退出");
}

/// 窗口和它的画面。窗口要等系统通知后才能创建，所以 App 里存的是 Option。
struct Screen {
    window: Arc<Window>, // Arc：窗口由这里和 surface 共同持有
    surface: Surface<'static>,
    config: SurfaceConfiguration,
    renderer: Renderer,
    /// 把系统的鼠标事件翻译给能点的三层界面：歌单页、正在播放页、播放条
    inputs: [egui_winit::State; 3],
    /// Win11 全局媒体键（SMTC）与系统托盘
    system: SystemBridge,
    visible: bool,
}

struct App {
    screen: Option<Screen>,
    proxy: EventLoopProxy<SystemEvent>,
    world: World,
    view: View,
    settings: Settings,
    demo: bool,
    /// 上次已落盘的播放记录 (歌单 ID, 歌曲编号)，变动时自动写入 settings.json
    saved_track: (Option<String>, Option<i64>),
    /// 正在搜索框里打字，快捷键暂停
    typing: bool,
    ctrl: bool,
    closing: bool,
    /// 鼠标在窗口里的位置（物理像素）
    mouse: (f32, f32),
    /// 上次点击顶部拖动栏的时间和位置，用来识别双击最大化
    last_title_click: Option<(Instant, (f32, f32))>,
    last_frame: Instant,
    last_tick: Instant,
    next_frame: Instant,
    /// 刚有鼠标或键盘操作，下一帧要尽快画
    awake: bool,
}

impl App {
    fn new(world: World, settings: Settings, demo: bool, proxy: EventLoopProxy<SystemEvent>) -> Self {
        let now = Instant::now();
        let mut view = View::new();
        view.start_frosted(settings.frosted);
        let saved_track = (settings.playlist.clone(), settings.last_song);
        Self {
            screen: None,
            proxy,
            world,
            view,
            settings,
            demo,
            saved_track,
            typing: false,
            ctrl: false,
            closing: false,
            mouse: (0.0, 0.0),
            last_title_click: None,
            last_frame: now,
            last_tick: now,
            next_frame: now,
            awake: true,
        }
    }

    fn redraw(&mut self) {
        let Some(screen) = &mut self.screen else { return };
        if !screen.visible {
            return;
        }
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32();
        self.last_frame = now;

        // 动画每帧最多走 0.1 秒，窗口被遮住后再出现也不会跳变
        self.view.tick(&self.world, dt.min(0.1));
        let geometry = screen.geometry(&self.view);
        self.view.paint(&self.world.player, &geometry);

        let Some(outcome) = screen.draw(&self.world, &self.view, &geometry) else { return };
        if let Some(scroll) = outcome.scroll {
            self.view.browse.set_scroll(scroll);
        }
        self.view.find = false;
        self.typing = outcome.typing;
        if let Some(platform) = outcome.platform {
            // 输入法、剪贴板等
            screen.inputs[0].handle_platform_output(&screen.window, platform);
        }
        let edge = screen.resize_dir(self.mouse, self.view.maximized).map(resize_cursor);
        screen.window.set_cursor(match (edge, self.view.dragging, self.view.hover, outcome.cursor) {
            (Some(icon), ..) => icon,
            (None, true, ..) => CursorIcon::Grabbing,
            (None, _, Some(_), _) => CursorIcon::Grab,
            (None, .., egui::CursorIcon::PointingHand) => CursorIcon::Pointer,
            _ => CursorIcon::Default,
        });
        if let Some(action) = outcome.action {
            self.act(action);
        }
    }

    /// 记住用户的选择；演示模式不改
    fn remember(&mut self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
        if !self.demo {
            self.settings.save();
        }
    }

    fn active_playlist(&self) -> Option<usize> {
        self.view.browse.current.playlist().or(Some(self.view.browse.home))
    }

    fn show_window(&mut self) {
        if let Some(screen) = &mut self.screen {
            screen.visible = true;
            screen.window.set_visible(true);
            screen.window.set_minimized(false);
            screen.window.focus_window();
            screen.window.request_redraw();
        }
        self.awake = true;
        self.world.on_window_focused(self.active_playlist());
    }

    fn hide_to_tray(&mut self) {
        if let Some(screen) = &mut self.screen {
            screen.visible = false;
            screen.window.set_visible(false);
        }
    }

    fn request_close(&mut self) {
        if self.world.close_to_tray {
            self.hide_to_tray();
        } else {
            self.closing = true;
        }
    }

    /// 把世界里新产生的本地设置/恢复跳转/当前曲目同步到界面和 settings.json
    fn sync_world_state(&mut self) {
        if let Some(pl) = self.world.pending_open_playlist.take()
            && pl < self.world.library.playlists.len()
        {
            self.view.browse.open(&self.world.library, pl);
            self.world.ensure_playlist_loaded(pl);
        }
        if self.world.settings_dirty {
            self.world.settings_dirty = false;
            let music_dir = self.world.music_dir.as_ref().map(|p| p.to_string_lossy().into_owned());
            let mut local_likes: Vec<String> = self.world.local_likes.iter().cloned().collect();
            local_likes.sort();
            self.remember(|s| {
                s.music_dir = music_dir;
                s.local_likes = local_likes;
            });
        }
        if !self.demo
            && let Some(song) = self.world.player.song(&self.world.library)
        {
            let pl_id = self
                .world
                .player
                .playlist
                .and_then(|i| self.world.library.playlists.get(i))
                .map(|p| p.id.clone());
            let now_track = (pl_id.clone(), Some(song.db));
            if now_track != self.saved_track {
                self.saved_track = now_track;
                let db = song.db;
                self.remember(|s| {
                    if pl_id.is_some() {
                        s.playlist = pl_id;
                    }
                    s.last_song = Some(db);
                });
            }
        }
    }

    fn act(&mut self, action: Action) {
        perform(&mut self.world, &mut self.view, &action);
        match action {
            Action::Play(playlist, _) => {
                let id = self.world.library.playlists.get(playlist).map(|list| list.id.clone());
                let db = self.world.player.song(&self.world.library).map(|s| s.db);
                self.saved_track = (id.clone(), db);
                self.remember(|settings| {
                    settings.playlist = id;
                    settings.last_song = db;
                });
            }
            Action::Mode(mode) => self.remember(|settings| settings.mode = mode),
            Action::Frosted(frosted) => self.remember(|settings| settings.frosted = frosted),
            Action::Lyrics(on) => self.remember(|settings| settings.lyrics = on),
            Action::Translation(on) => {
                self.world.book.translation = on;
                self.remember(|settings| settings.translation = on);
            }
            Action::Volume(v) => {
                self.world.set_volume(v);
                let (vol, muted) = (self.world.volume, self.world.muted);
                self.remember(|s| {
                    s.volume = vol;
                    s.muted = muted;
                });
            }
            Action::ToggleMute => {
                self.world.toggle_mute();
                let muted = self.world.muted;
                self.remember(|s| s.muted = muted);
            }
            Action::CloseToTray(on) => {
                self.world.close_to_tray = on;
                self.remember(|s| s.close_to_tray = on);
                self.world.notify(if on { "点关闭按钮时将隐藏到右下角托盘" } else { "点关闭按钮时将直接退出" }, 2.6);
            }
            Action::PickMusicFolder => self.world.pick_music_folder(),
            Action::Quality(quality) => {
                self.world.set_quality(quality);
                self.remember(|settings| settings.quality = quality);
            }
            Action::Demo => {
                let frosted = self.view.frosted();
                let maximized = self.view.maximized;
                self.world = World::demo();
                self.view = View::new();
                self.view.start_frosted(frosted);
                self.view.maximized = maximized;
                self.demo = true;
            }
            Action::ConnectNetease => {
                let frosted = self.view.frosted();
                let maximized = self.view.maximized;
                self.settings = Settings::load();
                let mut world = World::netease(&self.settings);
                world.book.enabled = self.settings.lyrics;
                world.book.translation = self.settings.translation;
                world.player.mode = self.settings.mode;
                self.saved_track = (self.settings.playlist.clone(), self.settings.last_song);
                self.world = world;
                self.view = View::new();
                self.view.start_frosted(frosted);
                self.view.maximized = maximized;
                self.demo = false;
            }
            Action::RetryQr => self.world.retry_qr(),
            Action::Refresh => {
                let active = self.active_playlist();
                self.world.refresh(active, false);
            }
            Action::RefreshPlaylist(index) => self.world.refresh_playlist(index),
            Action::Logout => {
                self.world.logout();
                self.view.browse = browse::Browse::new();
            }
            Action::Minimize => {
                if let Some(screen) = &self.screen {
                    screen.window.set_minimized(true);
                }
            }
            Action::Maximize => self.toggle_maximize(),
            Action::Close => self.request_close(),
            _ => {}
        }
        self.sync_world_state();
    }

    fn toggle_maximize(&mut self) {
        if let Some(screen) = &self.screen {
            let next = !screen.window.is_maximized();
            screen.window.set_maximized(next);
            self.view.maximized = next;
        }
    }

    fn mouse_moved(&mut self, position: PhysicalPosition<f64>) {
        self.mouse = (position.x as f32, position.y as f32);
        let Some(screen) = &self.screen else { return };
        let (x, y) = screen.geometry(&self.view).to_wave(self.mouse.0, self.mouse.1);
        self.view.hover = timeline::contains(x, y).then_some(x);
        // 拖动开始后，鼠标移出进度条也继续跟随
        if self.view.dragging {
            self.world.player.scrub(timeline::progress_at(x));
        }
    }

    /// 命中无边框窗口的缩放边缘或顶部拖动区时由窗口自己处理，返回 true
    fn handle_window_chrome(&mut self) -> bool {
        let Some(screen) = &self.screen else { return false };
        if let Some(dir) = screen.resize_dir(self.mouse, self.view.maximized) {
            let _ = screen.window.drag_resize_window(dir);
            return true;
        }
        if screen.in_drag_bar(self.mouse) {
            let now = Instant::now();
            let double = self.last_title_click.is_some_and(|(t, p)| {
                now.duration_since(t) < Duration::from_millis(400)
                    && (p.0 - self.mouse.0).hypot(p.1 - self.mouse.1) < 8.0
            });
            if double {
                self.last_title_click = None;
                self.toggle_maximize();
            } else {
                self.last_title_click = Some((now, self.mouse));
                let _ = screen.window.drag_window();
            }
            return true;
        }
        false
    }

    fn mouse_button(&mut self, pressed: bool) {
        if self.view.dragging && !pressed {
            self.world.player.settle(); // 松手时才真正让音频引擎跳转
        }
        self.view.dragging = pressed && self.view.hover.is_some() && !self.world.player.queue.is_empty();
        if let (true, Some(x)) = (self.view.dragging, self.view.hover) {
            self.world.player.scrub(timeline::progress_at(x));
        }
    }

    fn key(&mut self, key: Key<&str>, repeat: bool) {
        if self.ctrl {
            match key {
                Key::Character("f" | "F") => {
                    self.view.set_expanded(false);
                    self.view.find = true;
                }
                Key::Character("r" | "R") if !repeat => self.act(Action::Refresh),
                _ => {}
            }
            return;
        }
        if self.typing {
            return; // 交给搜索框
        }
        match key {
            // 快进快退和音量可以按住不放，其他键只响应第一下
            Key::Named(NamedKey::ArrowRight) => self.world.player.skip(5.0),
            Key::Named(NamedKey::ArrowLeft) => self.world.player.skip(-5.0),
            Key::Character("-" | "_") => self.act(Action::Volume(self.world.volume - 0.05)),
            Key::Character("=" | "+") => self.act(Action::Volume(self.world.volume + 0.05)),
            _ if repeat => {}
            Key::Named(NamedKey::F5) => self.act(Action::Refresh),
            Key::Named(NamedKey::Escape) if self.view.expanded() => self.view.set_expanded(false),
            Key::Named(NamedKey::Escape) => self.act(Action::Search(String::new())),
            Key::Named(NamedKey::Space) => self.act(Action::Toggle),
            Key::Named(NamedKey::ArrowDown) => self.view.turn_mood(1, &self.world),
            Key::Named(NamedKey::ArrowUp) => self.view.turn_mood(MOODS.len() - 1, &self.world),
            Key::Character("s" | "S") => self.act(Action::Frosted(!self.view.frosted())),
            Key::Character("m" | "M") => self.act(Action::Mode(self.world.player.mode.following())),
            Key::Character("l" | "L") => self.act(Action::Lyrics(!self.world.book.enabled)),
            Key::Character(text) => {
                if let Ok(n @ 1..=5) = text.parse::<usize>() {
                    self.view.choose_mood(n - 1);
                }
            }
            _ => {}
        }
    }
}

impl Screen {
    fn new(event_loop: &ActiveEventLoop, proxy: EventLoopProxy<SystemEvent>) -> Self {
        let mut attributes = Window::default_attributes()
            .with_title("Tuns")
            .with_decorations(false)
            .with_visible(false)
            .with_inner_size(LogicalSize::new(1220, 780))
            .with_min_inner_size(LogicalSize::new(1160, 680));
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
            if let Ok(icon) = Icon::from_resource(1, Some(PhysicalSize::new(32, 32))) {
                attributes = attributes.with_window_icon(Some(icon));
            }
            if let Ok(icon) = Icon::from_resource(1, Some(PhysicalSize::new(48, 48))) {
                attributes = attributes.with_taskbar_icon(Some(icon));
            }
        }
        let window = Arc::new(event_loop.create_window(attributes).expect("无法创建窗口"));
        apply_windows_chrome(&window);
        // 先把窗口类大/小图标和圆角全部设好再显示，避免 Win11 任务栏在首帧就锁死默认白板图标
        window.set_visible(true);
        let system = SystemBridge::new(&window, proxy);

        let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(window.clone()).expect("无法创建画面");
        let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .expect("找不到显卡");

        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .expect("显卡不支持这个窗口");
        // 调色板已经是 sRGB 数值，不需要显卡再转换一次
        config.format = config.format.remove_srgb_suffix();

        let renderer = Renderer::new(&adapter, config.format);
        surface.configure(&renderer.device, &config);
        let inputs = [&renderer.layers.library, &renderer.layers.playing, &renderer.layers.bar].map(|layer| {
            let scale = Some(window.scale_factor() as f32);
            egui_winit::State::new(layer.ctx.clone(), egui::ViewportId::ROOT, &window, scale, None, None)
        });
        Self { window, surface, config, renderer, inputs, system, visible: true }
    }

    fn geometry(&self, view: &View) -> Geometry {
        Geometry::new(self.config.width, self.config.height, self.window.scale_factor() as f32, view.expand.value)
    }

    fn resize_dir(&self, (x, y): (f32, f32), maximized: bool) -> Option<ResizeDirection> {
        if maximized {
            return None;
        }
        let dpi = self.window.scale_factor() as f32;
        let edge = RESIZE_EDGE * dpi;
        let (w, h) = (self.config.width as f32, self.config.height as f32);
        let left = x < edge;
        let right = x > w - edge;
        let top = y < edge;
        let bottom = y > h - edge;
        match (left, right, top, bottom) {
            (true, _, true, _) => Some(ResizeDirection::NorthWest),
            (_, true, true, _) => Some(ResizeDirection::NorthEast),
            (true, _, _, true) => Some(ResizeDirection::SouthWest),
            (_, true, _, true) => Some(ResizeDirection::SouthEast),
            (true, ..) => Some(ResizeDirection::West),
            (_, true, ..) => Some(ResizeDirection::East),
            (_, _, true, _) => Some(ResizeDirection::North),
            (_, _, _, true) => Some(ResizeDirection::South),
            _ => None,
        }
    }

    fn in_drag_bar(&self, (x, y): (f32, f32)) -> bool {
        let dpi = self.window.scale_factor() as f32;
        let buttons_left = self.config.width as f32 - WIN_BTN * 3.0 * dpi;
        y < TOP * dpi && x < buttons_left
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            (self.config.width, self.config.height) = (width, height);
            self.surface.configure(&self.renderer.device, &self.config);
        }
    }

    fn draw(&mut self, world: &World, view: &View, g: &Geometry) -> Option<Outcome> {
        let frame = match self.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(frame) | CurrentSurfaceTexture::Suboptimal(frame) => frame,
            CurrentSurfaceTexture::Outdated | CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.renderer.device, &self.config);
                return None;
            }
            // 被遮住或暂时取不到画面：跳过这一帧
            _ => return None,
        };
        let [library, playing, bar] = &mut self.inputs;
        let inputs = Inputs {
            library: library.take_egui_input(&self.window),
            playing: playing.take_egui_input(&self.window),
            bar: bar.take_egui_input(&self.window),
        };
        let target = renderer::view(&frame.texture);
        let result = self.renderer.draw(world, view, g, inputs, &target);
        self.renderer.queue.present(frame);
        Some(result)
    }
}

impl ApplicationHandler<SystemEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.screen.is_none() {
            self.screen = Some(Screen::new(event_loop, self.proxy.clone()));
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: SystemEvent) {
        self.awake = true;
        match event {
            SystemEvent::Media(media) => match media {
                MediaControlEvent::Play if !self.world.player.playing => self.act(Action::Toggle),
                MediaControlEvent::Pause if self.world.player.playing => self.act(Action::Toggle),
                MediaControlEvent::Toggle => self.act(Action::Toggle),
                MediaControlEvent::Next => self.act(Action::Next),
                MediaControlEvent::Previous => self.act(Action::Previous),
                MediaControlEvent::Stop if self.world.player.playing => self.act(Action::Toggle),
                MediaControlEvent::SetPosition(pos) => self.world.player.seek(pos.0.as_secs_f32()),
                MediaControlEvent::SeekBy(dir, dur) => {
                    let delta = dur.as_secs_f32() * if matches!(dir, SeekDirection::Forward) { 1.0 } else { -1.0 };
                    self.world.player.skip(delta);
                }
                _ => {}
            },
            SystemEvent::TrayToggleWindow => {
                let shown = self.screen.as_ref().is_some_and(|s| s.visible && !s.window.is_minimized().unwrap_or(false));
                if shown {
                    self.hide_to_tray();
                } else {
                    self.show_window();
                }
            }
            SystemEvent::TrayPlayPause => self.act(Action::Toggle),
            SystemEvent::TrayPrevious => self.act(Action::Previous),
            SystemEvent::TrayNext => self.act(Action::Next),
            SystemEvent::TrayShow => self.show_window(),
            SystemEvent::TrayQuit => {
                self.closing = true;
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        self.awake |= !matches!(event, WindowEvent::RedrawRequested);
        if matches!(event, WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. })
            && self.handle_window_chrome()
        {
            return;
        }
        // 键盘只在搜索框里打字时交给 egui，其余事件都给
        let keyboard = matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_));
        if let Some(screen) = &mut self.screen
            && !matches!(event, WindowEvent::RedrawRequested)
            && (!keyboard || self.typing)
        {
            for input in &mut screen.inputs {
                let _ = input.on_window_event(&screen.window, &event);
            }
        }
        match event {
            WindowEvent::CloseRequested => {
                self.request_close();
                if self.closing {
                    event_loop.exit();
                }
            }
            WindowEvent::Resized(size) => {
                if let Some(screen) = &mut self.screen {
                    self.view.maximized = screen.window.is_maximized();
                    screen.resize(size.width, size.height);
                    screen.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
                if self.closing {
                    event_loop.exit();
                }
            }
            WindowEvent::CursorMoved { position, .. } => self.mouse_moved(position),
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.mouse_button(state == ElementState::Pressed)
            }
            WindowEvent::CursorLeft { .. } => self.view.hover = None,
            // 切回窗口时静默同步歌单；切走时松开拖动状态
            WindowEvent::Focused(true) => self.world.on_window_focused(self.active_playlist()),
            WindowEvent::Focused(false) => self.mouse_button(false),
            WindowEvent::ModifiersChanged(modifiers) => self.ctrl = modifiers.state().control_key(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.key(event.logical_key.as_ref(), event.repeat)
            }
            _ => {}
        }
    }

    /// 事件处理完后调用：到点就请求重绘，否则睡到下一帧
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.closing {
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        let visible = self.screen.as_ref().is_some_and(|s| s.visible);
        let fast = visible
            && (self.awake
                || self.view.busy()
                || self.screen.as_ref().is_some_and(|screen| screen.renderer.layers.moving(self.view.expanded())));
        // 动画刚开始时，不必等完上一个慢帧
        if fast {
            self.next_frame = self.next_frame.min(now + FAST_FRAME);
        }
        if now >= self.next_frame {
            // 播放队列和网易云/音频事件在这里推进，窗口隐藏在托盘时也照常接歌
            self.world.tick((now - self.last_tick).as_secs_f32(), self.view.dragging);
            self.sync_world_state();
            self.last_tick = now;
            self.awake = false;
            if let Some(screen) = &mut self.screen {
                screen.system.sync(&self.world);
                if screen.visible {
                    screen.window.request_redraw();
                }
            }
            self.next_frame = now
                + match (visible, fast, self.view.raining()) {
                    (false, ..) => Duration::from_millis(120),
                    (true, true, _) => FAST_FRAME,
                    (true, false, true) => RAIN_FRAME,
                    (true, false, false) => IDLE_FRAME,
                };
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_frame));
    }
}

/// 用户的操作如何改变播放状态和画面
fn perform(world: &mut World, view: &mut View, action: &Action) {
    match action {
        Action::Play(playlist, index) => world.player.play(&world.library, *playlist, *index),
        Action::PlaySongs(songs, index) => world.player.play_songs(&world.library, songs, *index),
        Action::Jump(index) => {
            world.player.jump(&world.library, *index);
            view.graph.home();
        }
        Action::PlayNext(song) => world.player.play_next(&world.library, *song),
        Action::PlayLater(song) => world.player.play_later(&world.library, *song),
        Action::Remove(index) => world.player.remove(*index),
        Action::Mode(mode) => world.player.set_mode(*mode),
        Action::Scroll(by) => view.graph.scroll(*by),
        Action::Home => view.graph.home(),
        Action::Open(playlist) => {
            view.browse.open(&world.library, *playlist);
            world.ensure_playlist_loaded(*playlist);
        }
        Action::Search(query) => view.browse.search(&world.library, query.clone()),
        Action::CloudSearch(query) => {
            world.cloud_search(query.clone());
            view.browse.cloud(&world.library, query.clone());
        }
        Action::Toggle => world.player.toggle(&world.library),
        Action::Next => world.player.next(&world.library),
        Action::Previous => world.player.previous(&world.library),
        Action::Expand(expanded) => view.set_expanded(*expanded),
        Action::Like(song) => world.like(*song),
        Action::Frosted(frosted) => view.set_frosted(*frosted),
        Action::Lyrics(on) => {
            world.book.enabled = *on;
            if *on {
                view.set_expanded(true); // 歌词在播放页里
            }
        }
        Action::RefreshPlaylist(_)
        | Action::Translation(_)
        | Action::Volume(_)
        | Action::ToggleMute
        | Action::CloseToTray(_)
        | Action::PickMusicFolder
        | Action::Demo
        | Action::ConnectNetease
        | Action::RetryQr
        | Action::Refresh
        | Action::Logout
        | Action::Quality(_)
        | Action::Minimize
        | Action::Maximize
        | Action::Close => {}
    }
    if let Some(tap) = ui::tap(action) {
        view.controls.tap(tap);
    }
}

fn resize_cursor(dir: ResizeDirection) -> CursorIcon {
    match dir {
        ResizeDirection::East | ResizeDirection::West => CursorIcon::EwResize,
        ResizeDirection::North | ResizeDirection::South => CursorIcon::NsResize,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::NwseResize,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::NeswResize,
    }
}

/// 为进程设置独立的 AppUserModelID，避免 Win11 任务栏沿用通用占位图标缓存
fn set_app_user_model_id() {
    #[cfg(target_os = "windows")]
    {
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn SetCurrentProcessExplicitAppUserModelID(app_id: *const u16) -> i32;
        }
        let id: Vec<u16> = "MIOICE.Tuns.MusicPlayer".encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SetCurrentProcessExplicitAppUserModelID(id.as_ptr());
        }
    }
}

/// 在 Windows 11 上给无边框窗口开启原生圆角，并同步设置窗口类的大/小图标保证任务栏与 Alt+Tab 正常显示
fn apply_windows_chrome(window: &Window) {
    #[cfg(target_os = "windows")]
    {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        #[link(name = "dwmapi")]
        unsafe extern "system" {
            fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const u32, size: u32) -> i32;
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetModuleHandleW(name: *const u16) -> isize;
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn LoadImageW(hinst: isize, name: usize, kind: u32, cx: i32, cy: i32, flags: u32) -> isize;
            fn SetClassLongPtrW(hwnd: isize, index: i32, new_long: isize) -> isize;
            fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
            fn GetSystemMetrics(index: i32) -> i32;
        }
        const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
        const DWMWCP_ROUND: u32 = 2;
        const IMAGE_ICON: u32 = 1;
        const LR_SHARED: u32 = 0x8000;
        const GCLP_HICON: i32 = -14;
        const GCLP_HICONSM: i32 = -34;
        const WM_SETICON: u32 = 0x0080;
        const SM_CXICON: i32 = 11;
        const SM_CYICON: i32 = 12;
        const SM_CXSMICON: i32 = 49;
        const SM_CYSMICON: i32 = 50;
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            let hwnd = win32.hwnd.get();
            unsafe {
                DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND, 4);
                let hinst = GetModuleHandleW(std::ptr::null());
                let big = LoadImageW(hinst, 1, IMAGE_ICON, GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON), LR_SHARED);
                let small = LoadImageW(hinst, 1, IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_SHARED);
                if big != 0 {
                    SetClassLongPtrW(hwnd, GCLP_HICON, big);
                    SendMessageW(hwnd, WM_SETICON, 1, big);
                }
                if small != 0 {
                    SetClassLongPtrW(hwnd, GCLP_HICONSM, small);
                    SendMessageW(hwnd, WM_SETICON, 0, small);
                }
            }
        }
    }
}
