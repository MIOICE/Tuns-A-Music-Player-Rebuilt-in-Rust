//! Windows 系统集成：
//! - 全局媒体键与 Win11 音量浮窗/锁屏歌曲卡片（SMTC，通过 souvlaki）
//! - 右下角系统托盘图标与右键播控菜单（通过 tray-icon）

use crate::world::World;
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig};
use std::time::Duration;
use tray_icon::{
    MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};
use winit::{event_loop::EventLoopProxy, window::Window};

/// 从系统媒体键或托盘发往主事件循环的事件
#[derive(Debug)]
pub enum SystemEvent {
    Media(MediaControlEvent),
    TrayToggleWindow,
    TrayPlayPause,
    TrayPrevious,
    TrayNext,
    TrayShow,
    TrayQuit,
}

const ID_PLAY: &str = "tray_play";
const ID_PREV: &str = "tray_prev";
const ID_NEXT: &str = "tray_next";
const ID_SHOW: &str = "tray_show";
const ID_QUIT: &str = "tray_quit";

/// 注册全局托盘与菜单回调，收到事件立刻唤醒 winit 事件循环（即使窗口已隐藏）
pub fn install_tray_hooks(proxy: EventLoopProxy<SystemEvent>) {
    let p1 = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
            let _ = p1.send_event(SystemEvent::TrayToggleWindow);
        }
    }));
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
        let mapped = match event.id.0.as_str() {
            ID_PLAY => Some(SystemEvent::TrayPlayPause),
            ID_PREV => Some(SystemEvent::TrayPrevious),
            ID_NEXT => Some(SystemEvent::TrayNext),
            ID_SHOW => Some(SystemEvent::TrayShow),
            ID_QUIT => Some(SystemEvent::TrayQuit),
            _ => None,
        };
        if let Some(ev) = mapped {
            let _ = proxy.send_event(ev);
        }
    })));
}

pub struct SystemBridge {
    controls: Option<MediaControls>,
    tray: Option<TrayIcon>,
    play_item: Option<MenuItem>,
    last_song: Option<i64>,
    last_playing: Option<bool>,
    last_title: String,
}

impl SystemBridge {
    pub fn new(window: &Window, proxy: EventLoopProxy<SystemEvent>) -> Self {
        let controls = init_smtc(window, proxy);
        let (tray, play_item) = init_tray();
        Self { controls, tray, play_item, last_song: None, last_playing: None, last_title: String::new() }
    }

    /// 仅在歌曲或播放状态变化时同步给 Win11 SMTC 与托盘提示，平时零开销
    pub fn sync(&mut self, world: &World) {
        let song = world.player.song(&world.library);
        let song_id = song.map(|s| s.db);
        let playing = song.is_some() && world.player.playing;

        if song_id != self.last_song {
            self.last_song = song_id;
            if let Some(controls) = &mut self.controls {
                if let Some(s) = song {
                    let cover = s.cover_url.as_deref().map(|u| {
                        let sep = if u.contains('?') { '&' } else { '?' };
                        format!("{u}{sep}param=300y300")
                    });
                    let _ = controls.set_metadata(MediaMetadata {
                        title: Some(&s.title),
                        artist: Some(&s.artist),
                        album: if s.album.is_empty() { None } else { Some(&s.album) },
                        cover_url: cover.as_deref(),
                        duration: (s.seconds > 0).then(|| Duration::from_secs(s.seconds as u64)),
                    });
                } else {
                    let _ = controls.set_metadata(MediaMetadata::default());
                }
            }
            let tip = match song {
                Some(s) if !s.artist.is_empty() => format!("Tuns · {} - {}", s.title, s.artist),
                Some(s) => format!("Tuns · {}", s.title),
                None => "Tuns".into(),
            };
            if tip != self.last_title {
                self.last_title = tip.clone();
                if let Some(tray) = &self.tray {
                    let _ = tray.set_tooltip(Some(tip));
                }
            }
        }

        if Some(playing) != self.last_playing {
            self.last_playing = Some(playing);
            if let Some(controls) = &mut self.controls {
                let progress = Some(MediaPosition(Duration::from_secs_f32(world.player.position.max(0.0))));
                let state = match (song.is_some(), playing) {
                    (false, _) => MediaPlayback::Stopped,
                    (true, true) => MediaPlayback::Playing { progress },
                    (true, false) => MediaPlayback::Paused { progress },
                };
                let _ = controls.set_playback(state);
            }
            if let Some(item) = &self.play_item {
                item.set_text(if playing { "暂停" } else { "播放" });
            }
        }
    }
}

fn init_smtc(window: &Window, proxy: EventLoopProxy<SystemEvent>) -> Option<MediaControls> {
    #[cfg(target_os = "windows")]
    let hwnd = {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as *mut std::ffi::c_void),
            _ => None,
        }
    };
    #[cfg(not(target_os = "windows"))]
    let hwnd = {
        let _ = window;
        None
    };

    let config = PlatformConfig { dbus_name: "tuns", display_name: "Tuns", hwnd };
    let mut controls = MediaControls::new(config).ok()?;
    controls
        .attach(move |event| {
            let _ = proxy.send_event(SystemEvent::Media(event));
        })
        .ok()?;
    Some(controls)
}

fn init_tray() -> (Option<TrayIcon>, Option<MenuItem>) {
    let menu = Menu::new();
    let play = MenuItem::with_id(ID_PLAY, "播放 / 暂停", true, None);
    let prev = MenuItem::with_id(ID_PREV, "上一首", true, None);
    let next = MenuItem::with_id(ID_NEXT, "下一首", true, None);
    let show = MenuItem::with_id(ID_SHOW, "显示主窗口", true, None);
    let quit = MenuItem::with_id(ID_QUIT, "退出 Tuns", true, None);
    let _ = menu.append(&play);
    let _ = menu.append(&prev);
    let _ = menu.append(&next);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&show);
    let _ = menu.append(&quit);

    let icon = tray_icon_image();
    let mut builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("Tuns");
    if let Some(icon) = icon {
        builder = builder.with_icon(icon);
    }
    (builder.build().ok(), Some(play))
}

fn tray_icon_image() -> Option<tray_icon::Icon> {
    #[cfg(target_os = "windows")]
    if let Ok(icon) = tray_icon::Icon::from_resource(1, Some((32, 32))) {
        return Some(icon);
    }
    let img = image::load_from_memory(include_bytes!("../assets/app-icon.png")).ok()?.to_rgba8();
    let small = image::imageops::resize(&img, 32, 32, image::imageops::FilterType::Lanczos3);
    tray_icon::Icon::from_rgba(small.into_raw(), 32, 32).ok()
}
