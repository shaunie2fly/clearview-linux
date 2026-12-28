use bytemuck::{Pod, Zeroable};
use clearview_common::hex_to_srgb_luma;
use eframe::egui_wgpu::{self, CallbackTrait};
use eframe::wgpu;
use std::collections::HashMap;

pub const WGSL_SOURCE: &str = include_str!("../shaders/optical_assist.wgsl");

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct OpticalParams {
    pub texel_size: [f32; 2],
    pub axis_dir: [f32; 2],
    pub uv_rect: [f32; 4],
    pub strength: f32,
    pub halo_clamp: f32,
    pub smart_dark_amount: f32,
    pub bg_luma_floor: f32,
    pub fg_luma_ceil: f32,
    pub output_is_srgb: u32,
    pub _pad: [u32; 2],
}

const _: () = assert!(std::mem::size_of::<OpticalParams>() == 64);

/// Compute texture UV crop `[u_min, v_min, u_max, v_max]` for `visible` within `full`.
pub fn compute_uv_rect(full: eframe::egui::Rect, visible: eframe::egui::Rect) -> [f32; 4] {
    let fw = full.width().max(1e-4);
    let fh = full.height().max(1e-4);
    let u0 = ((visible.min.x - full.min.x) / fw).clamp(0.0, 1.0);
    let v0 = ((visible.min.y - full.min.y) / fh).clamp(0.0, 1.0);
    let u1 = ((visible.max.x - full.min.x) / fw).clamp(0.0, 1.0);
    let v1 = ((visible.max.y - full.min.y) / fh).clamp(0.0, 1.0);
    [u0, v0, u1, v1]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewportSlot {
    Playground,
    BlindA,
    BlindB,
    Reader,
}

#[allow(clippy::too_many_arguments)]
pub fn build_params(
    width: u32,
    height: u32,
    axis_deg: f32,
    strength: f32,
    halo_clamp: f32,
    smart_dark_amount: f32,
    bg_hex: &str,
    fg_hex: &str,
    target_is_srgb: bool,
    uv_rect: [f32; 4],
) -> OpticalParams {
    let rad = axis_deg.to_radians();
    let bg_luma_floor = hex_to_srgb_luma(bg_hex).unwrap_or(0.085);
    let fg_luma_ceil = hex_to_srgb_luma(fg_hex).unwrap_or(0.84);
    OpticalParams {
        texel_size: [1.0 / width.max(1) as f32, 1.0 / height.max(1) as f32],
        axis_dir: [rad.cos(), rad.sin()],
        uv_rect,
        strength: strength.clamp(0.0, 1.0),
        halo_clamp: halo_clamp.clamp(0.05, 0.35),
        smart_dark_amount: smart_dark_amount.clamp(0.0, 1.0),
        bg_luma_floor,
        fg_luma_ceil,
        output_is_srgb: u32::from(target_is_srgb),
        _pad: [0, 0],
    }
}

struct SlotResources {
    width: u32,
    height: u32,
    _texture: wgpu::Texture,
    _view: wgpu::TextureView,
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

pub struct OpticalPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    pub target_is_srgb: bool,
    slots: HashMap<ViewportSlot, SlotResources>,
}

impl OpticalPipeline {
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("optical_assist_wgsl"),
            source: wgpu::ShaderSource::Wgsl(WGSL_SOURCE.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("optical_assist_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("optical_assist_pl"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("optical_assist_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("optical_assist_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        Self {
            pipeline,
            bind_group_layout,
            sampler,
            target_is_srgb: target_format.is_srgb(),
            slots: HashMap::new(),
        }
    }

    pub fn upload_rgba(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot: ViewportSlot,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) {
        let needs_alloc = self
            .slots
            .get(&slot)
            .is_none_or(|s| s.width != width || s.height != height);
        if needs_alloc {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("optical_assist_src"),
                size: wgpu::Extent3d {
                    width: width.max(1),
                    height: height.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                // Keep non-sRGB so smart_polarity & halation guard stay in perceptual sRGB space.
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let initial = build_params(
                width,
                height,
                90.0,
                0.0,
                0.18,
                0.0,
                "#16181D",
                "#D6DAE2",
                self.target_is_srgb,
                [0.0, 0.0, 1.0, 1.0],
            );
            let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("optical_assist_uniform"),
                size: std::mem::size_of::<OpticalParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&uniform_buf, 0, bytemuck::bytes_of(&initial));
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("optical_assist_bg"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: uniform_buf.as_entire_binding(),
                    },
                ],
            });
            self.slots.insert(
                slot,
                SlotResources {
                    width,
                    height,
                    _texture: texture,
                    _view: view,
                    uniform_buf,
                    bind_group,
                },
            );
        }

        if let Some(res) = self.slots.get(&slot) {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &res._texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * width),
                    rows_per_image: Some(height),
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    pub fn update_params(&self, queue: &wgpu::Queue, slot: ViewportSlot, params: OpticalParams) {
        if let Some(res) = self.slots.get(&slot) {
            queue.write_buffer(&res.uniform_buf, 0, bytemuck::bytes_of(&params));
        }
    }
}

pub struct OpticalPaintCallback {
    pub slot: ViewportSlot,
    pub params: OpticalParams,
    pub upload: Option<(u32, u32, Vec<u8>)>,
}

impl CallbackTrait for OpticalPaintCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &egui_wgpu::ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(pipe) = callback_resources.get_mut::<OpticalPipeline>() {
            if let Some((w, h, ref rgba)) = self.upload {
                pipe.upload_rgba(device, queue, self.slot, w, h, rgba);
            }
            pipe.update_params(queue, self.slot, self.params);
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: eframe::egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &egui_wgpu::CallbackResources,
    ) {
        if let Some(pipe) = callback_resources.get::<OpticalPipeline>() {
            if let Some(res) = pipe.slots.get(&self.slot) {
                render_pass.set_pipeline(&pipe.pipeline);
                render_pass.set_bind_group(0, &res.bind_group, &[]);
                render_pass.draw(0..3, 0..1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_layout_and_build_params() {
        assert_eq!(std::mem::size_of::<OpticalParams>(), 64);
        let p = build_params(
            640,
            480,
            90.0,
            0.35,
            0.18,
            1.0,
            "#16181D",
            "#D6DAE2",
            true,
            [0.0, 0.0, 1.0, 1.0],
        );
        assert!(p.axis_dir[0].abs() < 1e-5);
        assert!((p.axis_dir[1] - 1.0).abs() < 1e-5);
        assert_eq!(p.output_is_srgb, 1);
        assert!((p.bg_luma_floor - 0.094).abs() < 0.01);
        assert!((p.fg_luma_ceil - 0.854).abs() < 0.01);

        // Scrolled full rect (-200, -100)..(+800, +500) clipped to (0, 0)..(500, 300)
        let full = eframe::egui::Rect::from_min_max(
            eframe::egui::pos2(-200.0, -100.0),
            eframe::egui::pos2(800.0, 500.0),
        );
        let vis = full.intersect(eframe::egui::Rect::from_min_max(
            eframe::egui::pos2(0.0, 0.0),
            eframe::egui::pos2(500.0, 300.0),
        ));
        let uv = compute_uv_rect(full, vis);
        assert!((uv[0] - 0.2).abs() < 1e-4);
        assert!((uv[1] - 100.0 / 600.0).abs() < 1e-4);
        assert!((uv[2] - 0.7).abs() < 1e-4);
        assert!((uv[3] - 400.0 / 600.0).abs() < 1e-4);
    }

    #[test]
    fn wgsl_compiles_on_wgpu_if_adapter_available() {
        let instance = wgpu::Instance::default();
        let adapter = pollster_block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()));
        let Ok(adapter) = adapter else {
            return;
        };
        let Ok((device, _queue)) = pollster_block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else {
            return;
        };
        let _pipe = OpticalPipeline::new(&device, wgpu::TextureFormat::Bgra8UnormSrgb);
    }

    fn pollster_block_on<F: std::future::Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
        fn noop(_: *const ()) {}
        fn clone(p: *const ()) -> RawWaker {
            RawWaker::new(p, &VTABLE)
        }
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
        let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
        let mut cx = Context::from_waker(&waker);
        let mut fut = std::pin::pin!(fut);
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => std::thread::yield_now(),
            }
        }
    }
}
