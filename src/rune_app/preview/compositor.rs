use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use rune::compose::{Compositor, DeviceKey, Frame};
use rune::render::EffectSite;

use crate::rune_app::preview::frame::{
    MAX_PREVIEW_MEMORY_BYTES, PREVIEW_RGBA_BYTES_PER_PIXEL, PreviewFrame,
};
use crate::rune_app::preview::shared::{PreviewError, PreviewFrameSender, PreviewShared};
use crate::rune_app::preview::state::{PreviewMode, PreviewState};
use crate::rune_app::state::AppState;

pub const PREVIEW_EFFECT_MARK: u32 = 1;
pub const PREVIEW_EVENT_WIDTH: u32 = 1280;
pub const PREVIEW_EVENT_HEIGHT: u32 = 720;
pub const PREVIEW_MAX_TEXTURE_EDGE: u32 = native_stream_types::MAX_NATIVE_PREVIEW_EDGE;
pub const PREVIEW_MAX_PIXELS: usize =
    native_stream_types::PREVIEW_SENSOR_BOUNDS.max_pixels() as usize;
pub const PREVIEW_STORAGE_BYTES: usize = (PREVIEW_MAX_PIXELS + 3) & !3;
pub const PREVIEW_PARAMS_BYTES: usize = 16;
pub const PAINT_IMMEDIATE_BYTES: u32 = 32;
pub const MAX_PREVIEW_GPU_BYTES: usize = MAX_PREVIEW_MEMORY_BYTES;

const COMPUTE_WGSL: &str = r#"
struct Params { size: vec2<u32>, pad0: u32, pad1: u32 }
@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> pixels: array<u32>;
@group(0) @binding(2) var image: texture_storage_2d<rgba8unorm, write>;

@compute @workgroup_size(8, 8)
fn draw(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= params.size.x || id.y >= params.size.y) {
        return;
    }
    let index = id.y * params.size.x + id.x;
    let word = pixels[index / 4u];
    let value = (word >> ((index % 4u) * 8u)) & 255u;
    var color = vec3<f32>(0.0, 0.0, 0.0);
    if (value == 1u) {
        color = vec3<f32>(1.0, 0.803921568627451, 0.0);
    } else if (value == 2u) {
        color = vec3<f32>(0.0, 0.7215686274509804, 1.0);
    }
    textureStore(image, vec2<i32>(i32(id.x), i32(id.y)), vec4<f32>(color, 1.0));
}
"#;

const PAINT_WGSL: &str = r#"
struct Place { rect: vec4<f32>, viewport: vec2<f32>, encoded: f32, pad: f32 }
var<immediate> place: Place;
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var filtering: sampler;

struct Out { @builtin(position) position: vec4<f32>, @location(0) uv: vec2<f32> }

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let at = (place.rect.xy + corner * place.rect.zw) / place.viewport * 2.0 - 1.0;
    return Out(vec4<f32>(at.x, -at.y, 0.0, 1.0), corner);
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let c = textureSample(image, filtering, in.uv).rgb;
    return vec4<f32>(select(pow(c, vec3<f32>(2.2)), c, place.encoded > 0.5), 1.0);
}
"#;

pub fn validate_gpu_capabilities(
    features: rune_gpu::Features,
    limits: &rune_gpu::Limits,
) -> Result<(), PreviewError> {
    if !features.contains(rune_gpu::Features::IMMEDIATES) {
        return Err(PreviewError::GpuFeatureUnavailable {
            feature: rune_gpu::Features::IMMEDIATES,
            available: features,
        });
    }
    if limits.max_immediate_size < PAINT_IMMEDIATE_BYTES {
        return Err(PreviewError::ImmediateSizeTooSmall {
            available: limits.max_immediate_size,
            required: PAINT_IMMEDIATE_BYTES,
        });
    }
    if limits.max_texture_dimension_2d < PREVIEW_MAX_TEXTURE_EDGE {
        return Err(PreviewError::TextureDimensionTooSmall {
            available: limits.max_texture_dimension_2d,
            required: PREVIEW_MAX_TEXTURE_EDGE,
        });
    }
    if limits.max_storage_buffer_binding_size < PREVIEW_STORAGE_BYTES as u64 {
        return Err(PreviewError::StorageBufferLimitTooSmall {
            available: limits.max_storage_buffer_binding_size,
            required: PREVIEW_STORAGE_BYTES as u64,
        });
    }
    Ok(())
}

pub fn preview_gpu_bytes(width: u32, height: u32) -> Result<usize, PreviewError> {
    if width == 0 || height == 0 {
        return Err(PreviewError::InvalidFrameDimensions { width, height });
    }
    let pixel_product = u64::from(width).saturating_mul(u64::from(height));
    let pixels = match usize::try_from(pixel_product) {
        Ok(pixels) => pixels,
        Err(_) => {
            return Err(PreviewError::GpuBudgetExceeded {
                required_bytes: usize::MAX,
                limit_bytes: MAX_PREVIEW_GPU_BYTES,
            });
        }
    };
    let texture_bytes = match pixels.checked_mul(PREVIEW_RGBA_BYTES_PER_PIXEL) {
        Some(bytes) => bytes,
        None => {
            return Err(PreviewError::GpuBudgetExceeded {
                required_bytes: usize::MAX,
                limit_bytes: MAX_PREVIEW_GPU_BYTES,
            });
        }
    };
    let total = match PREVIEW_STORAGE_BYTES
        .checked_add(PREVIEW_PARAMS_BYTES)
        .and_then(|base| base.checked_add(texture_bytes))
    {
        Some(total) => total,
        None => {
            return Err(PreviewError::GpuBudgetExceeded {
                required_bytes: usize::MAX,
                limit_bytes: MAX_PREVIEW_GPU_BYTES,
            });
        }
    };
    if total > MAX_PREVIEW_GPU_BYTES {
        return Err(PreviewError::GpuBudgetExceeded {
            required_bytes: total,
            limit_bytes: MAX_PREVIEW_GPU_BYTES,
        });
    }
    Ok(total)
}

fn create_paint_pipeline(
    device: &rune_gpu::Device,
    module: &rune_gpu::ShaderModule,
    bind_group_layout: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) -> rune_gpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("preview-paint-layout"),
        bind_group_layouts: &[Some(bind_group_layout)],
        immediate_size: PAINT_IMMEDIATE_BYTES,
    });
    device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
        label: Some("preview-paint"),
        layout: Some(&layout),
        vertex: rune_gpu::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(rune_gpu::FragmentState {
            module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        primitive: rune_gpu::PrimitiveState {
            topology: rune_gpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

struct FrameTexture {
    _texture: rune_gpu::Texture,
    _view: rune_gpu::TextureView,
    compute_group: rune_gpu::BindGroup,
    paint_group: rune_gpu::BindGroup,
    width: u32,
    height: u32,
    sequence: u64,
    texture_bytes: usize,
}

struct PreviewEngine {
    key: DeviceKey,
    compute_pipeline: rune_gpu::ComputePipeline,
    compute_layout: rune_gpu::BindGroupLayout,
    paint_module: rune_gpu::ShaderModule,
    paint_layout: rune_gpu::BindGroupLayout,
    paint_pipelines: HashMap<rune_gpu::TextureFormat, rune_gpu::RenderPipeline>,
    params: rune_gpu::Buffer,
    pixels: rune_gpu::Buffer,
    sampler: rune_gpu::Sampler,
    frame: Option<FrameTexture>,
}

impl PreviewEngine {
    fn new(device: &rune_gpu::Device, key: DeviceKey) -> Result<Self, PreviewError> {
        rune::gpu::register_wgsl_compiler();
        let limits = device.limits();
        validate_gpu_capabilities(device.features(), &limits)?;
        let compute_module = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("preview-compute"),
            source: rune_gpu::ShaderSource::Wgsl(COMPUTE_WGSL.into()),
        });
        let compute_stage = rune_gpu::ShaderStages::COMPUTE;
        let compute_layout =
            device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                label: Some("preview-compute-layout"),
                entries: &[
                    rune_gpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: compute_stage,
                        count: None,
                        ty: rune_gpu::BindingType::Buffer {
                            ty: rune_gpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                    },
                    rune_gpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: compute_stage,
                        count: None,
                        ty: rune_gpu::BindingType::Buffer {
                            ty: rune_gpu::BufferBindingType::Storage { read_only: true },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                    },
                    rune_gpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: compute_stage,
                        count: None,
                        ty: rune_gpu::BindingType::StorageTexture {
                            access: rune_gpu::StorageTextureAccess::WriteOnly,
                            format: rune_gpu::TextureFormat::Rgba8Unorm,
                            view_dimension: rune_gpu::TextureViewDimension::D2,
                        },
                    },
                ],
            });
        let compute_pipeline_layout =
            device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                label: Some("preview-compute-pipeline-layout"),
                bind_group_layouts: &[Some(&compute_layout)],
                immediate_size: 0,
            });
        let compute_pipeline =
            device.create_compute_pipeline(&rune_gpu::ComputePipelineDescriptor {
                label: Some("preview-compute"),
                layout: Some(&compute_pipeline_layout),
                module: &compute_module,
                entry_point: Some("draw"),
                compilation_options: Default::default(),
                cache: None,
            });
        let paint_entry = |binding, ty| rune_gpu::BindGroupLayoutEntry {
            binding,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let paint_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("preview-paint-layout"),
            entries: &[
                paint_entry(
                    0,
                    rune_gpu::BindingType::Texture {
                        sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                        view_dimension: rune_gpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                paint_entry(
                    1,
                    rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                ),
            ],
        });
        let paint_module = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("preview-paint"),
            source: rune_gpu::ShaderSource::Wgsl(PAINT_WGSL.into()),
        });
        let params = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("preview-params"),
            size: PREVIEW_PARAMS_BYTES as u64,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let pixels = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("preview-pixels"),
            size: PREVIEW_STORAGE_BYTES as u64,
            usage: rune_gpu::BufferUsages::STORAGE | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
            label: Some("preview-sampler"),
            mag_filter: rune_gpu::FilterMode::Linear,
            min_filter: rune_gpu::FilterMode::Linear,
            ..Default::default()
        });
        let mut paint_pipelines = HashMap::new();
        for format in [
            rune_gpu::TextureFormat::Bgra8Unorm,
            rune_gpu::TextureFormat::Bgra8UnormSrgb,
            rune_gpu::TextureFormat::Rgba8UnormSrgb,
            rune_gpu::TextureFormat::Rgba8Unorm,
        ] {
            paint_pipelines.insert(
                format,
                create_paint_pipeline(device, &paint_module, &paint_layout, format),
            );
        }
        Ok(Self {
            key,
            compute_pipeline,
            compute_layout,
            paint_module,
            paint_layout,
            paint_pipelines,
            params,
            pixels,
            sampler,
            frame: None,
        })
    }

    fn create_frame_texture(
        &self,
        device: &rune_gpu::Device,
        width: u32,
        height: u32,
        sequence: u64,
        texture_bytes: usize,
    ) -> FrameTexture {
        let texture = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("preview-frame"),
            size: rune_gpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::Rgba8Unorm,
            usage: rune_gpu::TextureUsages::STORAGE_BINDING
                | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let compute_group = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("preview-compute-group"),
            layout: &self.compute_layout,
            entries: &[
                rune_gpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params.as_entire_binding(),
                },
                rune_gpu::BindGroupEntry {
                    binding: 1,
                    resource: self.pixels.as_entire_binding(),
                },
                rune_gpu::BindGroupEntry {
                    binding: 2,
                    resource: rune_gpu::BindingResource::TextureView(&view),
                },
            ],
        });
        let paint_group = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("preview-paint-group"),
            layout: &self.paint_layout,
            entries: &[
                rune_gpu::BindGroupEntry {
                    binding: 0,
                    resource: rune_gpu::BindingResource::TextureView(&view),
                },
                rune_gpu::BindGroupEntry {
                    binding: 1,
                    resource: rune_gpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        FrameTexture {
            _texture: texture,
            _view: view,
            compute_group,
            paint_group,
            width,
            height,
            sequence,
            texture_bytes,
        }
    }

    fn has_frame(&self) -> bool {
        self.frame.is_some()
    }

    fn current_sequence(&self) -> Option<u64> {
        self.frame.as_ref().map(|frame| frame.sequence)
    }

    fn retained_bytes(&self) -> usize {
        PREVIEW_STORAGE_BYTES
            .saturating_add(PREVIEW_PARAMS_BYTES)
            .saturating_add(self.frame.as_ref().map_or(0, |frame| frame.texture_bytes))
    }

    fn release_frame(&mut self) {
        self.frame = None;
    }

    fn upload_and_compute(
        &mut self,
        f: &mut Frame<'_, AppState>,
        frame: &PreviewFrame,
    ) -> Result<(), PreviewError> {
        if frame.width == 0
            || frame.height == 0
            || frame.width > PREVIEW_MAX_TEXTURE_EDGE
            || frame.height > PREVIEW_MAX_TEXTURE_EDGE
        {
            return Err(PreviewError::InvalidFrameDimensions {
                width: frame.width,
                height: frame.height,
            });
        }
        let total_bytes = preview_gpu_bytes(frame.width, frame.height)?;
        let texture_bytes =
            total_bytes.saturating_sub(PREVIEW_STORAGE_BYTES.saturating_add(PREVIEW_PARAMS_BYTES));
        let needs_texture = self
            .frame
            .as_ref()
            .is_none_or(|current| current.width != frame.width || current.height != frame.height);
        if needs_texture {
            let new_frame = self.create_frame_texture(
                f.device,
                frame.width,
                frame.height,
                frame.sequence,
                texture_bytes,
            );
            self.frame = Some(new_frame);
        }
        {
            let Some(frame_state) = self.frame.as_mut() else {
                return Err(PreviewError::FrameTextureUnavailable);
            };
            frame_state.sequence = frame.sequence;
        }
        let params = [frame.width, frame.height, 0_u32, 0_u32];
        let mut params_bytes = [0_u8; PREVIEW_PARAMS_BYTES];
        for (chunk, value) in params_bytes.chunks_exact_mut(4).zip(params.iter()) {
            for (slot, byte) in chunk.iter_mut().zip(value.to_le_bytes()) {
                *slot = byte;
            }
        }
        f.write_buffer(&self.params, 0, &params_bytes);
        let pixels: &[u8] = frame.pixels.as_ref();
        let payload_len = pixels.len();
        let aligned = payload_len & !3_usize;
        if aligned > 0 {
            let Some(full) = pixels.get(..aligned) else {
                return Err(PreviewError::InvalidUploadRange {
                    offset: 0,
                    length: aligned,
                });
            };
            f.write_buffer(&self.pixels, 0, full);
        }
        if aligned < payload_len {
            let Some(tail) = pixels.get(aligned..) else {
                return Err(PreviewError::InvalidUploadRange {
                    offset: aligned,
                    length: payload_len.saturating_sub(aligned),
                });
            };
            let mut padded = [0_u8; 4];
            for (target, byte) in padded.iter_mut().zip(tail.iter().copied()) {
                *target = byte;
            }
            f.write_buffer(&self.pixels, aligned as u64, &padded);
        }
        let workgroups_x = frame.width.div_ceil(8);
        let workgroups_y = frame.height.div_ceil(8);
        let Some(frame_state) = self.frame.as_ref() else {
            return Err(PreviewError::FrameTextureUnavailable);
        };
        {
            let mut pass = f.encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.compute_pipeline);
            pass.set_bind_group(0, &frame_state.compute_group, &[]);
            pass.dispatch_workgroups(workgroups_x, workgroups_y, 1);
        }
        Ok(())
    }
}

pub struct PreviewCompositor {
    key: Option<DeviceKey>,
    engine: Option<PreviewEngine>,
    built: Arc<Mutex<Option<PreviewEngine>>>,
    shared: Option<Arc<PreviewShared>>,
    shared_slot: Arc<OnceLock<Arc<PreviewShared>>>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    wake_installed: bool,
}

impl Default for PreviewCompositor {
    fn default() -> Self {
        Self::new(None)
    }
}

impl PreviewCompositor {
    pub fn new(wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            key: None,
            engine: None,
            built: Arc::new(Mutex::new(None)),
            shared: None,
            shared_slot: Arc::new(OnceLock::new()),
            wake,
            wake_installed: false,
        }
    }

    pub fn with_wake(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::new(Some(wake))
    }

    pub fn shared_slot(&self) -> Arc<OnceLock<Arc<PreviewShared>>> {
        Arc::clone(&self.shared_slot)
    }

    fn clear_gpu(&mut self, shared: &PreviewShared) {
        self.engine = None;
        self.key = None;
        self.built = Arc::new(Mutex::new(None));
        shared.update_gpu_bytes(0);
    }

    fn take_built(&mut self) -> Option<PreviewEngine> {
        match self.built.lock() {
            Ok(mut slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        }
    }
}

impl Compositor<AppState> for PreviewCompositor {
    fn features(&self) -> rune_gpu::Features {
        rune_gpu::Features::IMMEDIATES
    }

    fn render(&mut self, f: &mut Frame<'_, AppState>) {
        f.rt.state.preview.observe_viewport(f.size.0, f.size.1);
        let shared = f.rt.state.preview.shared_handle();
        if self.shared_slot.get().is_none() {
            match self.shared_slot.set(Arc::clone(&shared)) {
                Ok(()) | Err(_) => {}
            }
        }
        if !self.wake_installed {
            if let Some(wake) = &self.wake {
                shared.install_wake(Arc::clone(wake));
            }
            self.shared = Some(Arc::clone(&shared));
            self.wake_installed = true;
        }
        shared.begin_render_frame();
        let mode = f.rt.state.preview.mode();
        if mode == PreviewMode::Hidden {
            if let Some(engine) = self.engine.as_mut() {
                engine.release_frame();
                shared.update_gpu_bytes(engine.retained_bytes());
            }
            f.draw_ui();
            return;
        }
        let device_key = f.device_key();
        let gpu_handle = f.gpu_handle();
        let lost = gpu_handle.as_ref().is_some_and(|gpu| gpu.is_lost());
        if lost {
            self.clear_gpu(&shared);
            shared.latch_error(PreviewError::DeviceLost);
            f.draw_ui();
            return;
        }
        if self.key != Some(device_key) {
            self.key = Some(device_key);
            self.engine = None;
            self.built = Arc::new(Mutex::new(None));
            shared.update_gpu_bytes(0);
            match gpu_handle {
                Some(gpu) if !crate::rune_app::state::headless_runtime_active() => {
                    let built = Arc::clone(&self.built);
                    let shared_worker = Arc::clone(&shared);
                    let wake = self.wake.clone();
                    std::thread::spawn(move || {
                        let result = if gpu.is_lost() {
                            Err(PreviewError::DeviceLost)
                        } else {
                            match gpu.with(|device, _| PreviewEngine::new(device, gpu.key())) {
                                Some(result) => result,
                                None => Err(PreviewError::DeviceLost),
                            }
                        };
                        match result {
                            Ok(engine) if !gpu.is_lost() => match built.lock() {
                                Ok(mut slot) => {
                                    *slot = Some(engine);
                                }
                                Err(poisoned) => {
                                    let mut slot = poisoned.into_inner();
                                    *slot = Some(engine);
                                    shared_worker.latch_error(PreviewError::StatePoisoned);
                                }
                            },
                            Ok(_) => shared_worker.latch_error(PreviewError::DeviceLost),
                            Err(error) => shared_worker.latch_error(error),
                        }
                        if let Some(wake) = wake {
                            wake();
                        }
                    });
                }
                _ => match PreviewEngine::new(f.device, device_key) {
                    Ok(engine) => {
                        shared.update_gpu_bytes(engine.retained_bytes());
                        self.engine = Some(engine);
                    }
                    Err(error) => shared.latch_error(error),
                },
            }
        } else if let Some(engine) = self.take_built() {
            if engine.key == device_key {
                shared.update_gpu_bytes(engine.retained_bytes());
                self.engine = Some(engine);
            }
        }
        if self.engine.is_none() {
            f.draw_ui();
            return;
        }
        let current_sequence = self
            .engine
            .as_ref()
            .and_then(PreviewEngine::current_sequence);
        let candidate = f.rt.state.preview.frame_for_render(current_sequence);
        if let Some(frame) = candidate {
            let result = match self.engine.as_mut() {
                Some(engine) => {
                    let uploaded = engine.upload_and_compute(f, &frame);
                    uploaded.map(|()| engine.retained_bytes())
                }
                None => Err(PreviewError::FrameTextureUnavailable),
            };
            match result {
                Ok(gpu_bytes) => {
                    shared.record_uploaded(&frame, gpu_bytes);
                    f.rt.state.preview.record_displayed_frame(frame);
                }
                Err(error) => shared.record_upload_failure(&frame, error),
            }
        }
        let active_frame = f.rt.state.preview.current_frame().cloned();
        let has_frame = self.engine.as_ref().is_some_and(PreviewEngine::has_frame);
        let (Some(active_frame), true) = (active_frame, has_frame) else {
            f.draw_ui();
            return;
        };
        let device = f.device;
        let clear = f.rt.clear_color();
        f.prepare_ui();
        let mut painted_frame: Option<Arc<PreviewFrame>> = None;
        if let Some(engine) = self.engine.as_mut() {
            let paint_module = &engine.paint_module;
            let paint_layout = &engine.paint_layout;
            let paint_pipelines = &mut engine.paint_pipelines;
            let frame_state = engine.frame.as_ref();
            let active_for_paint = Arc::clone(&active_frame);
            let mut hook = |pass: &mut rune_gpu::RenderPass<'_>, site: &EffectSite<'_>| {
                if site.mark != PREVIEW_EFFECT_MARK {
                    return;
                }
                let Some(frame_state) = frame_state else {
                    return;
                };
                if frame_state.sequence != active_for_paint.sequence {
                    return;
                }
                let [sx, sy, sw, sh] = site.scissor;
                pass.set_scissor_rect(sx, sy, sw, sh);
                let [x, y, w, h] = site.instance.rect;
                let [origin_x, origin_y] = site.origin;
                let [site_width, site_height] = site.size;
                let place = [
                    x - origin_x,
                    y - origin_y,
                    w,
                    h,
                    site_width as f32,
                    site_height as f32,
                    if site.srgb_blend { 1.0 } else { 0.0 },
                    0.0,
                ];
                let pipeline = paint_pipelines.entry(site.format).or_insert_with(|| {
                    create_paint_pipeline(device, paint_module, paint_layout, site.format)
                });
                let mut place_bytes = [0_u8; PAINT_IMMEDIATE_BYTES as usize];
                for (chunk, value) in place_bytes.chunks_exact_mut(4).zip(place.iter()) {
                    for (slot, byte) in chunk.iter_mut().zip(value.to_le_bytes()) {
                        *slot = byte;
                    }
                }
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &frame_state.paint_group, &[]);
                pass.set_immediates(0, &place_bytes);
                pass.draw(0..4, 0..1);
                painted_frame = Some(Arc::clone(&active_for_paint));
            };
            f.ui.draw_with(f.encoder, f.target, clear, &mut hook);
        }
        if let Some(frame) = painted_frame {
            shared.record_paint(&frame);
        }
    }

    fn release_gpu(&mut self) {
        self.engine = None;
        self.key = None;
        self.built = Arc::new(Mutex::new(None));
        if let Some(shared) = &self.shared {
            shared.update_gpu_bytes(0);
        }
    }

    fn animating(&self) -> bool {
        false
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn offscreen_work_pending(&self) -> bool {
        self.shared
            .as_ref()
            .is_some_and(|shared| shared.has_pending_for_display())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn offscreen_wake(
        &mut self,
        _rt: &mut rune::Runtime<AppState>,
        _gpu: Option<(&rune::render::Gpu, &mut rune::render::Renderer)>,
    ) -> Option<rune::compose::OffscreenUpdate> {
        if self
            .shared
            .as_ref()
            .is_some_and(|shared| shared.has_pending_for_display())
        {
            Some(rune::compose::OffscreenUpdate {
                redraw: true,
                used_window_renderer: false,
            })
        } else {
            None
        }
    }
}

pub fn sender_for_state(state: &PreviewState) -> PreviewFrameSender {
    state.frame_sender()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_limits() -> rune_gpu::Limits {
        let mut limits = rune_gpu::Limits::default();
        limits.max_immediate_size = PAINT_IMMEDIATE_BYTES;
        limits.max_texture_dimension_2d = PREVIEW_MAX_TEXTURE_EDGE;
        limits.max_storage_buffer_binding_size = PREVIEW_STORAGE_BYTES as u64;
        limits
    }

    #[test]
    fn gpu_capability_validation_checks_immediates_textures_and_storage() {
        let limits = valid_limits();
        assert!(validate_gpu_capabilities(rune_gpu::Features::IMMEDIATES, &limits).is_ok());
        assert!(matches!(
            validate_gpu_capabilities(rune_gpu::Features::empty(), &limits),
            Err(PreviewError::GpuFeatureUnavailable { .. })
        ));
        let mut small_immediate = limits.clone();
        small_immediate.max_immediate_size = PAINT_IMMEDIATE_BYTES - 1;
        assert!(matches!(
            validate_gpu_capabilities(rune_gpu::Features::IMMEDIATES, &small_immediate),
            Err(PreviewError::ImmediateSizeTooSmall { .. })
        ));
        let mut small_texture = limits.clone();
        small_texture.max_texture_dimension_2d = PREVIEW_MAX_TEXTURE_EDGE - 1;
        assert!(matches!(
            validate_gpu_capabilities(rune_gpu::Features::IMMEDIATES, &small_texture),
            Err(PreviewError::TextureDimensionTooSmall { .. })
        ));
        let mut small_storage = limits;
        small_storage.max_storage_buffer_binding_size = PREVIEW_STORAGE_BYTES as u64 - 1;
        assert!(matches!(
            validate_gpu_capabilities(rune_gpu::Features::IMMEDIATES, &small_storage),
            Err(PreviewError::StorageBufferLimitTooSmall { .. })
        ));
    }

    #[test]
    fn gpu_resource_budget_covers_event_preview_and_stays_under_memory_bound() {
        let event_bytes = preview_gpu_bytes(PREVIEW_EVENT_WIDTH, PREVIEW_EVENT_HEIGHT)
            .expect("event preview fits GPU budget");
        assert_eq!(
            event_bytes,
            PREVIEW_STORAGE_BYTES
                + PREVIEW_PARAMS_BYTES
                + (PREVIEW_EVENT_WIDTH as usize * PREVIEW_EVENT_HEIGHT as usize)
                    * PREVIEW_RGBA_BYTES_PER_PIXEL
        );
        assert!(event_bytes <= MAX_PREVIEW_GPU_BYTES);
        let max_square = preview_gpu_bytes(PREVIEW_MAX_TEXTURE_EDGE, PREVIEW_MAX_TEXTURE_EDGE)
            .expect("maximum preview square fits GPU budget");
        assert!(max_square <= MAX_PREVIEW_GPU_BYTES);
        assert!(matches!(
            preview_gpu_bytes(0, PREVIEW_EVENT_HEIGHT),
            Err(PreviewError::InvalidFrameDimensions { .. })
        ));
        assert!(matches!(
            preview_gpu_bytes(100_000, 100_000),
            Err(PreviewError::GpuBudgetExceeded { .. })
        ));
    }

    #[test]
    fn shader_and_resource_layout_contract_is_consistent_with_palette() {
        assert_eq!(PREVIEW_EFFECT_MARK, 1);
        assert_eq!(PAINT_IMMEDIATE_BYTES % 4, 0);
        assert_eq!(PREVIEW_PARAMS_BYTES % 4, 0);
        assert_eq!(PREVIEW_STORAGE_BYTES % 4, 0);
        assert!(PREVIEW_STORAGE_BYTES >= PREVIEW_MAX_PIXELS);
        assert!(PREVIEW_EVENT_WIDTH <= PREVIEW_MAX_TEXTURE_EDGE);
        assert!(PREVIEW_EVENT_HEIGHT <= PREVIEW_MAX_TEXTURE_EDGE);
        assert!(COMPUTE_WGSL.contains("@compute @workgroup_size(8, 8)"));
        assert!(COMPUTE_WGSL.contains("texture_storage_2d<rgba8unorm, write>"));
        assert!(COMPUTE_WGSL.contains("var<storage, read> pixels: array<u32>"));
        assert!(COMPUTE_WGSL.contains("0.803921568627451"));
        assert!(COMPUTE_WGSL.contains("0.7215686274509804"));
        assert!(PAINT_WGSL.contains("var<immediate> place: Place"));
        assert!(PAINT_WGSL.contains("textureSample(image, filtering, in.uv)"));
        assert!(PAINT_WGSL.contains("place.encoded > 0.5"));
        assert!(PAINT_WGSL.contains("@fragment"));
    }

    #[test]
    fn compositor_declares_immediates_and_stays_idle_at_rest() {
        let compositor = PreviewCompositor::default();
        assert_eq!(
            rune::compose::Compositor::<AppState>::features(&compositor),
            rune_gpu::Features::IMMEDIATES
        );
        assert!(!rune::compose::Compositor::<AppState>::animating(
            &compositor
        ));
        #[cfg(not(target_arch = "wasm32"))]
        assert!(!rune::compose::Compositor::<AppState>::offscreen_work_pending(&compositor));
        let state = PreviewState::with_queue_budget(1, 4);
        let sender = sender_for_state(&state);
        assert_eq!(sender.counters().backlog_frames, 0);
    }
}
