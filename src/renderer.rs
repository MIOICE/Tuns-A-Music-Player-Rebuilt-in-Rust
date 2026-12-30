//! 和显卡打交道的部分。
//!
//! 每帧几遍：
//!   1. scene.wgsl     → 640×400 画布（只有 6 档明暗）
//!   2. backdrop.wgsl  → 缩小并模糊，做磨砂背景
//!   3. layers.rs      → 几层文字，各自画到透明图上
//!   4. composite.wgsl → 全部合成到窗口，过渡动画在这里

use crate::{
    covers::HAZE,
    digits,
    geometry::{CANVAS, Geometry},
    layers::{self, Inputs, Layers, Outcome},
    mood::Params,
    overlay::Overlay,
    timeline,
    view::View,
    world::World,
};
use wgpu::*;

const CANVAS_FORMAT: TextureFormat = TextureFormat::R8Unorm;
const BACKDROP: [u32; 2] = [CANVAS[0] / 8, CANVAS[1] / 8]; // 与 backdrop.wgsl 的 shrink 一致

pub struct Renderer {
    pub device: Device,
    pub queue: Queue,
    pub layers: Layers,
    params: Buffer,
    frame: Buffer,
    canvas: TextureView,
    small: TextureView,
    backdrop: TextureView,
    wave: Texture,
    digits: Texture,
    haze: Texture,
    /// 未分配的文字层共用的 1×1 全透明占位纹理
    empty: TextureView,
    sampler: Sampler,
    scene: (RenderPipeline, BindGroup),
    shrink: (RenderPipeline, BindGroup),
    blur: (RenderPipeline, BindGroup),
    composite: RenderPipeline,
    /// 随窗口大小变化的部分
    sized: Option<Sized>,
}

struct Sized {
    size: [u32; 2],
    text: [Option<TextureView>; layers::COUNT],
    bind: BindGroup,
}

impl Renderer {
    /// `target` 是最终画面的像素格式，由窗口决定
    pub fn new(adapter: &Adapter, target: TextureFormat) -> Self {
        let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
            required_limits: adapter.limits(), // 放开贴图大小限制，大屏幕也能用
            memory_hints: MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .expect("无法打开显卡设备");

        let uniform = |label, size| {
            device.create_buffer(&BufferDescriptor {
                label: Some(label),
                size: size as u64,
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let params = uniform("params", size_of::<Params>());
        let frame = uniform("frame", size_of::<[[f32; 4]; 9]>());

        let drawn = TextureUsages::RENDER_ATTACHMENT;
        let canvas = view(&texture(&device, "canvas", CANVAS, CANVAS_FORMAT, drawn));
        let small = view(&texture(&device, "small", BACKDROP, TextureFormat::Rgba8Unorm, drawn));
        let backdrop = view(&texture(&device, "backdrop", BACKDROP, TextureFormat::Rgba8Unorm, drawn));
        let wave = texture(&device, "wave", timeline::SIZE, TextureFormat::R8Uint, TextureUsages::COPY_DST);
        let digits = texture(&device, "digits", digits::SIZE, TextureFormat::R8Uint, TextureUsages::COPY_DST);
        let haze = texture(&device, "haze", HAZE, TextureFormat::Rgba8Unorm, TextureUsages::COPY_DST);
        let empty_tex = texture(&device, "empty", [1, 1], layers::FORMAT, TextureUsages::COPY_DST);
        let empty_layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None };
        queue.write_texture(empty_tex.as_image_copy(), &[0, 0, 0, 0], empty_layout, extent(1, 1));
        let empty = view(&empty_tex);
        let sampler = device.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });

        // include_str! 在编译时把着色器源码嵌进程序
        let common = include_str!("shaders/common.wgsl");
        let scene = pipeline(&device, "fs", &[common, include_str!("shaders/scene.wgsl")], CANVAS_FORMAT);
        let frosted = [common, include_str!("shaders/backdrop.wgsl")];
        let shrink = pipeline(&device, "shrink", &frosted, TextureFormat::Rgba8Unorm);
        let blur = pipeline(&device, "blur", &frosted, TextureFormat::Rgba8Unorm);
        let composite = pipeline(&device, "fs", &[common, include_str!("shaders/composite.wgsl")], target);

        let scene_bind = bind(&device, &scene, &[(0, params.as_entire_binding())]);
        let shrink_bind = bind(&device, &shrink, &[(0, params.as_entire_binding()), (1, BindingResource::TextureView(&canvas))]);
        let blur_bind = bind(&device, &blur, &[(1, BindingResource::TextureView(&small))]);

        Self {
            layers: Layers::new(&device),
            device,
            queue,
            params,
            frame,
            canvas,
            small,
            backdrop,
            wave,
            digits,
            haze,
            empty,
            sampler,
            scene: (scene, scene_bind),
            shrink: (shrink, shrink_bind),
            blur: (blur, blur_bind),
            composite,
            sized: None,
        }
    }

    fn make_target(&self, index: usize, size: [u32; 2], cell: f32) -> TextureView {
        // 像素风歌词直接画在低分辨率的图上，一个点放大成一个大像素
        let tex_size = if index == layers::PIXEL_WORDS { layers::coarse(size, cell) } else { size };
        view(&texture(&self.device, "text", tex_size, layers::FORMAT, TextureUsages::RENDER_ATTACHMENT))
    }

    fn composite_bind(&self, text: &[Option<TextureView>; layers::COUNT]) -> BindGroup {
        let (wave, digits, haze) = (view(&self.wave), view(&self.digits), view(&self.haze));
        let slot = |i: usize| BindingResource::TextureView(text[i].as_ref().unwrap_or(&self.empty));
        bind(&self.device, &self.composite, &[
            (0, self.params.as_entire_binding()),
            (1, self.frame.as_entire_binding()),
            (2, BindingResource::Sampler(&self.sampler)),
            (3, BindingResource::TextureView(&self.canvas)),
            (4, BindingResource::TextureView(&self.backdrop)),
            (5, BindingResource::TextureView(&wave)),
            (6, BindingResource::TextureView(&digits)),
            (7, slot(0)),
            (8, slot(1)),
            (9, slot(2)),
            (10, slot(3)),
            (11, slot(4)),
            (12, BindingResource::TextureView(&haze)),
            (13, slot(5)),
            (14, slot(6)),
        ])
    }

    fn ensure_targets(&mut self, size: [u32; 2], cell: f32, need: [bool; layers::COUNT]) {
        if self.sized.as_ref().is_none_or(|sized| sized.size != size) {
            let text = std::array::from_fn(|i| need[i].then(|| self.make_target(i, size, cell)));
            let bind = self.composite_bind(&text);
            self.sized = Some(Sized { size, text, bind });
            return;
        }
        let missing = self.sized.as_ref().is_some_and(|s| (0..layers::COUNT).any(|i| need[i] && s.text[i].is_none()));
        if missing {
            let mut text = self.sized.take().expect("上面刚判断存在").text;
            for (i, slot) in text.iter_mut().enumerate() {
                if need[i] && slot.is_none() {
                    *slot = Some(self.make_target(i, size, cell));
                }
            }
            let bind = self.composite_bind(&text);
            self.sized = Some(Sized { size, text, bind });
        }
    }

    /// 画一帧到 `output`（窗口，或截图用的纹理）
    pub fn draw(
        &mut self,
        world: &World,
        scene: &View,
        g: &Geometry,
        inputs: Inputs,
        output: &TextureView,
    ) -> Outcome {
        let need = layers::needed(scene);
        self.ensure_targets(g.window.map(|n| n as u32), g.wave_scale, need);
        let sized = self.sized.as_ref().expect("上一行刚创建");

        self.queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&scene.params));
        self.queue.write_buffer(&self.frame, 0, bytemuck::bytes_of(&g.uniform(scene.expand.value, scene.browse.ghosts(), scene.style.value, scene.words.value)));
        self.upload(&self.wave, &scene.wave);
        self.upload(&self.digits, &scene.time_left);
        let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(HAZE[0] * 4), rows_per_image: None };
        self.queue.write_texture(self.haze.as_image_copy(), &scene.haze_bytes(), layout, extent(HAZE[0], HAZE[1]));
        let result = self.layers.draw((&self.device, &self.queue), &sized.text, world, scene, g, inputs);

        let mut encoder = self.device.create_command_encoder(&CommandEncoderDescriptor::default());
        if scene.style.value < 1.0 {
            // 磨砂风看不到像素场景，不用画
            fullscreen_pass(&mut encoder, &self.canvas, &self.scene.0, &self.scene.1);
            fullscreen_pass(&mut encoder, &self.small, &self.shrink.0, &self.shrink.1);
            fullscreen_pass(&mut encoder, &self.backdrop, &self.blur.0, &self.blur.1);
        }
        fullscreen_pass(&mut encoder, output, &self.composite, &sized.bind);
        self.queue.submit([encoder.finish()]);
        result
    }

    fn upload(&self, texture: &Texture, overlay: &Overlay) {
        let [w, h] = overlay.size;
        let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w), rows_per_image: None };
        self.queue.write_texture(texture.as_image_copy(), overlay.pixels(), layout, extent(w, h));
    }
}

pub fn extent(width: u32, height: u32) -> Extent3d {
    Extent3d { width, height, depth_or_array_layers: 1 }
}

pub fn view(texture: &Texture) -> TextureView {
    texture.create_view(&TextureViewDescriptor::default())
}

pub fn texture(device: &Device, label: &str, [w, h]: [u32; 2], format: TextureFormat, usage: TextureUsages) -> Texture {
    device.create_texture(&TextureDescriptor {
        label: Some(label),
        size: extent(w, h),
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format,
        usage: usage | TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

/// 绑定资源：数字对应着色器里的 @binding(…)
pub fn bind(device: &Device, pipeline: &RenderPipeline, resources: &[(u32, BindingResource)]) -> BindGroup {
    let entries: Vec<_> = resources
        .iter()
        .map(|(binding, resource)| BindGroupEntry { binding: *binding, resource: resource.clone() })
        .collect();
    device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &entries,
    })
}

/// `entry` 是着色器里每个像素要运行的函数名
pub fn pipeline(device: &Device, entry: &str, sources: &[&str], format: TextureFormat) -> RenderPipeline {
    let module = device.create_shader_module(ShaderModuleDescriptor {
        label: Some(entry),
        source: ShaderSource::Wgsl(sources.concat().into()),
    });
    device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some(entry),
        layout: None, // 让 wgpu 从着色器推导
        vertex: VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: MultisampleState::default(),
        fragment: Some(FragmentState {
            module: &module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        multiview_mask: None,
        cache: None,
    })
}

pub fn fullscreen_pass(encoder: &mut CommandEncoder, view: &TextureView, pipeline: &RenderPipeline, bind: &BindGroup) {
    let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind, &[]);
    pass.draw(0..3, 0..1);
}
