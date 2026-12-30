//! 不开窗口，按真实的时间推进动画并存成 PNG：`cargo run -- --shots`

use crate::{controls::Tap, geometry::Geometry, layers::{Inputs, blank_input}, renderer::{Renderer, extent, texture, view}, view::View, world::World};
use wgpu::*;

// 宽 × 4 字节是 256 的倍数，满足 wgpu 对每行对齐的要求
const SIZE: [u32; 2] = [2304, 1472];
const DPI: f32 = 2.0;

struct Studio {
    renderer: Renderer,
    target: Texture,
    world: World,
    view: View,
    /// 传给播放页的鼠标操作
    events: Vec<egui::Event>,
}

pub fn save_all(dir: &str) {
    std::fs::create_dir_all(dir).expect("无法创建截图文件夹");
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default())).expect("找不到显卡");
    let format = TextureFormat::Rgba8Unorm;
    let renderer = Renderer::new(&adapter, format);
    let usage = TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC;
    let target = texture(&renderer.device, "shot", SIZE, format, usage);
    let mut world = World::demo();
    world.player.scrub(0.3);
    let mut studio = Studio { renderer, target, world, view: View::new(), events: Vec::new() };
    studio.view.params.time = 8.0;

    for (style, frosted) in [("pixel", false), ("frosted", true)] {
        let save = |studio: &mut Studio, name: &str| studio.save(&format!("{dir}/{style}-{name}.png"));
        studio.world.player.play(&studio.world.library, 0, 1);
        studio.world.player.scrub(0.3);
        studio.view.set_frosted(frosted);
        if frosted {
            studio.run(0.18);
            save(&mut studio, "0-changing-style");
        }
        studio.run(2.0);
        save(&mut studio, "1-library");
        studio.view.set_expanded(true);
        studio.run(0.2);
        save(&mut studio, "2-expanding");
        studio.run(1.5);
        save(&mut studio, "3-playing");
        studio.world.player.toggle(&studio.world.library);
        studio.view.controls.tap(Tap::Toggle);
        studio.run(0.13);
        save(&mut studio, "4-pausing");
        studio.world.player.play(&studio.world.library, 0, 5);
        studio.run(2.0);
        save(&mut studio, "5-other-song");
        studio.view.set_expanded(false);
        studio.run(2.0);
        let other = 1 - studio.view.browse.current.playlist().unwrap_or(0);
        studio.view.browse.open(&studio.world.library, other);
        studio.run(0.2);
        save(&mut studio, "6-switching");
        studio.run(2.0);
        studio.view.browse.search(&studio.world.library, "灯塔".into());
        studio.run(0.25);
        save(&mut studio, "7-searching");
        studio.run(2.0);
        save(&mut studio, "8-found");
        studio.view.browse.search(&studio.world.library, String::new());
        studio.run(2.0);
        // 插播，分支长出来
        studio.view.set_expanded(true);
        studio.run(2.0);
        studio.world.player.play_next(&studio.world.library, 12);
        studio.run(0.22);
        save(&mut studio, "11-inserting");
        studio.world.player.play_next(&studio.world.library, 14);
        studio.world.player.set_mode(crate::player::Mode::LoopAll);
        studio.run(2.0);
        save(&mut studio, "12-branch");
        // 右键菜单
        let at = egui::pos2(170.0, 375.0);
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Default::default() };
        let moved = egui::Event::PointerMoved(at);
        studio.events = vec![moved.clone(), moved.clone(), button(true), button(false), moved.clone(), moved.clone(), moved.clone(), moved];
        for _ in 0..4 {
            studio.run(0.1);
            save(&mut studio, "14-menu");
        }
        studio.view.graph.scroll(4.0);
        studio.run(1.0);
        save(&mut studio, "13-scrolled");
        // 歌词
        studio.world.book.enabled = true;
        studio.view.set_expanded(true);
        studio.run(5.2);
        save(&mut studio, "9-lyrics");
        studio.view.set_frosted(!frosted);
        studio.run(0.2);
        save(&mut studio, "10-lyrics-changing-style");
        studio.view.set_frosted(frosted);
        studio.world.book.enabled = false;
        studio.view.set_expanded(false);
        studio.run(2.0);
    }
}

impl Studio {
    fn run(&mut self, seconds: f32) {
        let steps = (seconds * 60.0).round() as usize;
        for _ in 0..steps {
            self.world.tick(1.0 / 60.0, false);
            self.view.tick(&self.world, 1.0 / 60.0);
        }
    }

    fn save(&mut self, path: &str) {
        let g = Geometry::new(SIZE[0], SIZE[1], DPI, self.view.expand.value);
        self.view.paint(&self.world.player, &g);
        // egui 第一次运行只是在量尺寸，所以画两遍
        for _ in 0..2 {
            let input = || {
                let mut input = blank_input(&g);
                input.events.push(egui::Event::PointerGone); // 有事件才会重画
                input
            };
            let mut playing = input();
            if !self.events.is_empty() {
                playing.events = vec![self.events.remove(0)];
            }
            let inputs = Inputs { library: input(), playing, bar: input() };
            self.renderer.draw(&self.world, &self.view, &g, inputs, &view(&self.target));
        }

        // 显存不能直接读，要先复制到 CPU 能访问的缓冲区
        let Renderer { device, queue, .. } = &self.renderer;
        let [w, h] = SIZE;
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("readback"),
            size: (w * h * 4) as u64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            self.target.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buffer,
                layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
            },
            extent(w, h),
        );
        queue.submit([encoder.finish()]);
        buffer.map_async(MapMode::Read, .., |result| result.expect("读取画面失败"));
        device.poll(PollType::wait_indefinitely()).expect("等待显卡失败");
        let pixels = buffer.get_mapped_range(..).expect("读取画面失败").to_vec();
        image::save_buffer(path, &pixels, w, h, image::ColorType::Rgba8).expect("保存 PNG 失败");
        println!("{path}");
    }
}
