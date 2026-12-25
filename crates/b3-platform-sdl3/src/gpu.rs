//! SDL3 GPU device wrapper implementing [`GpuDevice`].
//!
//! Shader format selection (`MSL` vs `SPIRV`) is queried dynamically at runtime via
//! `SDL_GetGPUShaderFormats` with no OS-specific conditional compilation.

use std::collections::BTreeMap;
use std::ffi::CString;

use b3_platform::{
    BlendFactor, BufferId, CompareOp, CullMode, DrawCall, GpuDevice, PipelineDesc, PipelineId,
    PrimitiveTopology, ShaderFormatCap, ShaderId, ShaderStage, TextureDesc, TextureFormat,
    TextureId, VertexFormat,
};
use sdl3::VideoSubsystem;
use sdl3::gpu::{
    BlendFactor as SdlBlendFactor, Buffer, BufferRegion, BufferUsageFlags,
    CompareOp as SdlCompareOp, CullMode as SdlCullMode, Device, GraphicsPipeline, IndexElementSize,
    PrimitiveType, SampleCount, Sampler, SamplerCreateInfo, Shader, ShaderFormat,
    ShaderStage as SdlShaderStage, Texture, TextureCreateInfo, TextureFormat as SdlTextureFormat,
    TextureRegion, TextureTransferInfo, TextureType, TextureUsage, TransferBuffer,
    TransferBufferLocation, TransferBufferUsage, VertexElementFormat,
};
use sdl3::video::Window;

use crate::shader_compiler::{CompiledShaderArtifact, NagaShaderCompiler, ShaderReflection};

struct TextureRecord {
    desc: TextureDesc,
    handle: Option<Texture<'static>>,
}

struct BufferRecord {
    size: usize,
    handle: Option<Buffer>,
}

struct ShaderRecord {
    stage: ShaderStage,
    handle: Option<Shader>,
    _reflection: ShaderReflection,
}

struct PipelineRecord {
    _desc: PipelineDesc,
    handle: Option<GraphicsPipeline>,
}

struct PendingTextureUpload {
    texture_id: u64,
    mip_level: u32,
    data: Vec<u8>,
}

struct PendingBufferUpload {
    buffer_id: u64,
    offset: u32,
    data: Vec<u8>,
}

/// `SDL_GPU` device implementation with dynamic shader format negotiation and graceful
/// headless/dummy fallback when no hardware GPU driver is available.
pub struct Sdl3GpuDevice {
    device: Option<Device>,
    window_raw: *mut sdl3::sys::video::SDL_Window,
    default_sampler: Option<Sampler>,
    shader_cap: ShaderFormatCap,
    compiler: NagaShaderCompiler,
    next_id: u64,
    textures: BTreeMap<u64, TextureRecord>,
    buffers: BTreeMap<u64, BufferRecord>,
    shaders: BTreeMap<u64, ShaderRecord>,
    pipelines: BTreeMap<u64, PipelineRecord>,
    pending_texture_uploads: Vec<PendingTextureUpload>,
    pending_buffer_uploads: Vec<PendingBufferUpload>,
    pending_draws: Vec<DrawCall>,
    upload_xfer: Option<(u32, TransferBuffer)>,
    clear_color: [f32; 4],
    clear_depth: f32,
    clear_stencil: u8,
    viewport: [f32; 6],
    scissor: (i32, i32, u32, u32),
    swapchain_claimed: bool,
    swapchain_format: SdlTextureFormat,
    depth_format: SdlTextureFormat,
    depth_texture: Option<(u32, u32, Texture<'static>)>,
    frame_count: u64,
}

fn parse_dump_frame_config() -> Option<(u64, String)> {
    static CFG: std::sync::OnceLock<Option<(u64, String)>> = std::sync::OnceLock::new();
    CFG.get_or_init(|| {
        let raw = std::env::var("B3_DUMP_FRAME").ok()?;
        let (f_str, path) = raw.split_once(':')?;
        let frame = f_str.trim().parse::<u64>().ok()?;
        Some((frame, path.trim().to_string()))
    })
    .clone()
}

fn write_dump_ppm(
    path: &str,
    frame: u64,
    w: u32,
    h: u32,
    pixels: &[u8],
    is_bgra: bool,
) {
    let pixel_count = (w as usize).saturating_mul(h as usize);
    let mut rgb = Vec::with_capacity(pixel_count * 3);
    let mut non_black: u64 = 0;
    let mut sum_r: u64 = 0;
    let mut sum_g: u64 = 0;
    let mut sum_b: u64 = 0;
    for chunk in pixels.chunks_exact(4).take(pixel_count) {
        let (r, g, b) = if is_bgra {
            (chunk[2], chunk[1], chunk[0])
        } else {
            (chunk[0], chunk[1], chunk[2])
        };
        if r > 2 || g > 2 || b > 2 {
            non_black += 1;
        }
        sum_r += r as u64;
        sum_g += g as u64;
        sum_b += b as u64;
        rgb.push(r);
        rgb.push(g);
        rgb.push(b);
    }
    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut file_bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
    file_bytes.extend_from_slice(&rgb);
    let _ = std::fs::write(path, file_bytes);
    let denom = pixel_count.max(1) as f64;
    eprintln!(
        "DUMP_FRAME f={frame} path={path} size={w}x{h} non_black={:.1}% mean_rgb=({:.1},{:.1},{:.1})",
        (non_black as f64) * 100.0 / denom,
        sum_r as f64 / denom,
        sum_g as f64 / denom,
        sum_b as f64 / denom,
    );
}

// SAFETY: `Sdl3GpuDevice` is owned exclusively (`&mut self` for all mutating operations)
// and implements `Send` only (not `Sync`).
unsafe impl Send for Sdl3GpuDevice {}

impl Sdl3GpuDevice {
    /// Creates an `SDL_GPU` device requesting both `SPIRV` and `MSL` shader formats.
    ///
    /// Queries supported shader formats dynamically from the created device to select
    /// [`ShaderFormatCap::Msl`] or [`ShaderFormatCap::SpirV`]. If SDL reports no usable
    /// hardware GPU driver (for example under the dummy video driver in headless CI),
    /// falls back cleanly to a handle-tracking no-op mode.
    pub fn new(video: &VideoSubsystem, window: &Window) -> Self {
        let requested_formats = ShaderFormat::SPIRV | ShaderFormat::MSL;
        let device = Device::new(video, requested_formats, false).ok();

        let (device, default_sampler, shader_cap, swapchain_claimed, swapchain_format) = match device {
            Some(dev) => {
                let supported = dev.get_shader_formats();
                let cap = select_shader_format_cap(supported);
                match dev.with_window(window) {
                    Ok(claimed) => {
                        let sampler = claimed.create_sampler(SamplerCreateInfo::new()).ok();
                        let sw_fmt = claimed.get_swapchain_texture_format(window);
                        eprintln!("sdl3-gpu: hardware active (cap={cap:?}, swapchain_fmt={sw_fmt:?})");
                        (Some(claimed), sampler, cap, true, sw_fmt)
                    }
                    Err(e) => {
                        eprintln!("sdl3-gpu: with_window failed: {e}");
                        (None, None, cap, false, SdlTextureFormat::B8g8r8a8Unorm)
                    }
                }
            }
            None => (None, None, ShaderFormatCap::SpirV, false, SdlTextureFormat::B8g8r8a8Unorm),
        };

        let depth_format = if let Some(dev) = device.as_ref() {
            let candidates = [
                SdlTextureFormat::D24UnormS8Uint,
                SdlTextureFormat::D32FloatS8Uint,
                SdlTextureFormat::D32Float,
                SdlTextureFormat::D16Unorm,
            ];
            candidates
                .into_iter()
                .find(|&fmt| {
                    unsafe {
                        sdl3::sys::gpu::SDL_GPUTextureSupportsFormat(
                            dev.raw(),
                            std::mem::transmute::<SdlTextureFormat, sdl3::sys::gpu::SDL_GPUTextureFormat>(fmt),
                            sdl3::sys::gpu::SDL_GPUTextureType::_2D,
                            sdl3::sys::gpu::SDL_GPU_TEXTUREUSAGE_DEPTH_STENCIL_TARGET,
                        )
                    }
                })
                .unwrap_or(SdlTextureFormat::D32Float)
        } else {
            SdlTextureFormat::D24UnormS8Uint
        };

        let (w, h) = window.size_in_pixels();
        Self {
            device,
            window_raw: window.raw(),
            default_sampler,
            shader_cap,
            compiler: NagaShaderCompiler::new(),
            next_id: 1,
            textures: BTreeMap::new(),
            buffers: BTreeMap::new(),
            shaders: BTreeMap::new(),
            pipelines: BTreeMap::new(),
            pending_texture_uploads: Vec::new(),
            pending_buffer_uploads: Vec::new(),
            pending_draws: Vec::new(),
            upload_xfer: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            clear_depth: 1.0,
            clear_stencil: 0,
            viewport: [0.0, 0.0, w as f32, h as f32, 0.0, 1.0],
            scissor: (0, 0, w, h),
            swapchain_claimed,
            swapchain_format,
            depth_format,
            depth_texture: None,
            frame_count: 0,
        }
    }

    /// Returns `true` if a live hardware `SDL_GPUDevice` was created and claimed the window.
    pub fn is_hardware_active(&self) -> bool {
        self.device.is_some() && self.swapchain_claimed
    }

    /// Returns the number of frames presented so far.
    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}

/// Computes a centered letterbox/pillarbox viewport rectangle `(x, y, w, h)`
/// that fits `target_aspect` (`width / height`) inside a swapchain of `(sw_w, sw_h)` pixels.
pub fn compute_aspect_fit_viewport(sw_w: u32, sw_h: u32, target_aspect: f32) -> (f32, f32, f32, f32) {
    let fw = sw_w.max(1) as f32;
    let fh = sw_h.max(1) as f32;
    let aspect = target_aspect.max(0.01);
    if (fw / fh) > aspect {
        // Wider than target -> pillarbox (bars left/right).
        let vp_w = (fh * aspect).min(fw);
        let vp_x = (fw - vp_w) * 0.5;
        (vp_x, 0.0, vp_w, fh)
    } else {
        // Taller than target -> letterbox (bars top/bottom).
        let vp_h = (fw / aspect).min(fh);
        let vp_y = (fh - vp_h) * 0.5;
        (0.0, vp_y, fw, vp_h)
    }
}

/// Picks the preferred [`ShaderFormatCap`] from SDL's runtime capability bitmask.
pub fn select_shader_format_cap(supported: ShaderFormat) -> ShaderFormatCap {
    if (supported & ShaderFormat::MSL) != ShaderFormat::INVALID {
        ShaderFormatCap::Msl
    } else {
        ShaderFormatCap::SpirV
    }
}

fn map_texture_format(format: TextureFormat) -> SdlTextureFormat {
    match format {
        TextureFormat::Rgba8Unorm => SdlTextureFormat::R8g8b8a8Unorm,
        TextureFormat::Bc1RgbaUnorm => SdlTextureFormat::Bc1RgbaUnorm,
        TextureFormat::Bc2RgbaUnorm => SdlTextureFormat::Bc2RgbaUnorm,
        TextureFormat::Bc3RgbaUnorm => SdlTextureFormat::Bc3RgbaUnorm,
        TextureFormat::Depth24PlusStencil8 => SdlTextureFormat::D24UnormS8Uint,
    }
}

fn map_compare_op(op: CompareOp) -> SdlCompareOp {
    match op {
        CompareOp::Never => SdlCompareOp::Never,
        CompareOp::Less => SdlCompareOp::Less,
        CompareOp::Equal => SdlCompareOp::Equal,
        CompareOp::LessEqual => SdlCompareOp::LessOrEqual,
        CompareOp::Greater => SdlCompareOp::Greater,
        CompareOp::NotEqual => SdlCompareOp::NotEqual,
        CompareOp::GreaterEqual => SdlCompareOp::GreaterOrEqual,
        CompareOp::Always => SdlCompareOp::Always,
    }
}

fn map_blend_factor(factor: BlendFactor) -> SdlBlendFactor {
    match factor {
        BlendFactor::Zero => SdlBlendFactor::Zero,
        BlendFactor::One => SdlBlendFactor::One,
        BlendFactor::SrcColor => SdlBlendFactor::SrcColor,
        BlendFactor::OneMinusSrcColor => SdlBlendFactor::OneMinusSrcColor,
        BlendFactor::SrcAlpha => SdlBlendFactor::SrcAlpha,
        BlendFactor::OneMinusSrcAlpha => SdlBlendFactor::OneMinusSrcAlpha,
        BlendFactor::DstAlpha => SdlBlendFactor::DstAlpha,
        BlendFactor::OneMinusDstAlpha => SdlBlendFactor::OneMinusDstAlpha,
        BlendFactor::DstColor => SdlBlendFactor::DstColor,
        BlendFactor::OneMinusDstColor => SdlBlendFactor::OneMinusDstColor,
    }
}

fn map_cull_mode(cull: CullMode) -> SdlCullMode {
    match cull {
        CullMode::None => SdlCullMode::None,
        CullMode::Front => SdlCullMode::Front,
        CullMode::Back => SdlCullMode::Back,
    }
}

fn map_topology(topology: PrimitiveTopology) -> PrimitiveType {
    match topology {
        PrimitiveTopology::PointList => PrimitiveType::PointList,
        PrimitiveTopology::LineList => PrimitiveType::LineList,
        PrimitiveTopology::LineStrip => PrimitiveType::LineStrip,
        PrimitiveTopology::TriangleList => PrimitiveType::TriangleList,
        PrimitiveTopology::TriangleStrip => PrimitiveType::TriangleStrip,
    }
}

fn map_vertex_format(format: VertexFormat) -> VertexElementFormat {
    match format {
        VertexFormat::Float2 => VertexElementFormat::Float2,
        VertexFormat::Float3 => VertexElementFormat::Float3,
        VertexFormat::Float4 => VertexElementFormat::Float4,
        VertexFormat::Unorm8x4 => VertexElementFormat::Ubyte4Norm,
    }
}

fn map_shader_stage(stage: ShaderStage) -> SdlShaderStage {
    match stage {
        ShaderStage::Vertex => SdlShaderStage::Vertex,
        ShaderStage::Fragment => SdlShaderStage::Fragment,
    }
}

fn default_entry_point(stage: ShaderStage) -> &'static str {
    match stage {
        ShaderStage::Vertex => "vs_main",
        ShaderStage::Fragment => "fs_main",
    }
}

impl GpuDevice for Sdl3GpuDevice {
    fn shader_format_cap(&self) -> ShaderFormatCap {
        self.shader_cap
    }

    fn create_texture(&mut self, desc: TextureDesc) -> TextureId {
        let id = self.alloc_id();
        let handle = self.device.as_ref().and_then(|dev| {
            let usage = if desc.format == TextureFormat::Depth24PlusStencil8 {
                TextureUsage::DEPTH_STENCIL_TARGET
            } else {
                TextureUsage::SAMPLER
            };
            let info = TextureCreateInfo::new()
                .with_type(TextureType::_2D)
                .with_format(map_texture_format(desc.format))
                .with_usage(usage)
                .with_width(desc.width.max(1))
                .with_height(desc.height.max(1))
                .with_layer_count_or_depth(1)
                .with_num_levels(desc.mip_levels.max(1))
                .with_sample_count(SampleCount::NoMultiSampling);
            dev.create_texture(info).ok()
        });
        self.textures.insert(
            id,
            TextureRecord { desc, handle },
        );
        TextureId(id)
    }

    fn upload_texture_data(&mut self, id: TextureId, mip_level: u32, data: &[u8]) {
        if self.textures.contains_key(&id.0) && !data.is_empty() {
            self.pending_texture_uploads.push(PendingTextureUpload {
                texture_id: id.0,
                mip_level,
                data: data.to_vec(),
            });
        }
    }

    fn destroy_texture(&mut self, id: TextureId) {
        self.textures.remove(&id.0);
    }

    fn create_buffer(&mut self, size: usize) -> BufferId {
        let id = self.alloc_id();
        let handle = self.device.as_ref().and_then(|dev| {
            let clamped = u32::try_from(size.max(1)).unwrap_or(u32::MAX);
            dev.create_buffer()
                .with_usage(BufferUsageFlags::VERTEX | BufferUsageFlags::INDEX)
                .with_size(clamped)
                .build()
                .ok()
        });
        self.buffers.insert(
            id,
            BufferRecord { size, handle },
        );
        BufferId(id)
    }

    fn upload_buffer_data(&mut self, id: BufferId, offset: usize, data: &[u8]) {
        if self.buffers.contains_key(&id.0) && !data.is_empty() {
            let offset_u32 = u32::try_from(offset).unwrap_or(u32::MAX);
            self.pending_buffer_uploads.push(PendingBufferUpload {
                buffer_id: id.0,
                offset: offset_u32,
                data: data.to_vec(),
            });
        }
    }

    fn destroy_buffer(&mut self, id: BufferId) {
        self.buffers.remove(&id.0);
    }

    fn create_shader_wgsl(&mut self, stage: ShaderStage, wgsl_source: &str) -> ShaderId {
        let id = self.alloc_id();
        let entry = default_entry_point(stage);
        let reflection = NagaShaderCompiler::reflect_wgsl(wgsl_source).unwrap_or_default();
        let artifact = match self
            .compiler
            .compile_wgsl(wgsl_source, stage, entry, self.shader_cap)
        {
            Ok(a) => Some(a),
            Err(e) => {
                eprintln!("sdl3-gpu: naga compile failed ({stage:?}): {e}");
                None
            }
        };

        let handle = self.device.as_ref().and_then(|dev| {
            let artifact = artifact?;
            let sdl_stage = map_shader_stage(stage);
            match artifact {
                CompiledShaderArtifact::Msl {
                    source,
                    entry_point,
                } => {
                    let c_entry = CString::new(entry_point).ok()?;
                    match dev
                        .create_shader()
                        .with_code(ShaderFormat::MSL, source.as_bytes(), sdl_stage)
                        .with_entrypoint(&c_entry)
                        .with_samplers(reflection.num_samplers)
                        .with_uniform_buffers(reflection.num_uniform_buffers)
                        .with_storage_buffers(reflection.num_storage_buffers)
                        .with_storage_textures(reflection.num_storage_textures)
                        .build()
                    {
                        Ok(s) => Some(s),
                        Err(e) => {
                            eprintln!("sdl3-gpu: create_shader MSL failed ({stage:?}): {e}");
                            None
                        }
                    }
                }
                CompiledShaderArtifact::SpirV(words) => {
                    let mut bytes = Vec::with_capacity(words.len() * 4);
                    for word in words {
                        bytes.extend_from_slice(&word.to_le_bytes());
                    }
                    let c_entry = CString::new(entry).ok()?;
                    match dev
                        .create_shader()
                        .with_code(ShaderFormat::SPIRV, &bytes, sdl_stage)
                        .with_entrypoint(&c_entry)
                        .with_samplers(reflection.num_samplers)
                        .with_uniform_buffers(reflection.num_uniform_buffers)
                        .with_storage_buffers(reflection.num_storage_buffers)
                        .with_storage_textures(reflection.num_storage_textures)
                        .build()
                    {
                        Ok(s) => Some(s),
                        Err(e) => {
                            eprintln!("sdl3-gpu: create_shader SPIRV failed ({stage:?}): {e}");
                            None
                        }
                    }
                }
            }
        });

        self.shaders.insert(
            id,
            ShaderRecord {
                stage,
                handle,
                _reflection: reflection,
            },
        );
        ShaderId(id)
    }

    fn create_pipeline(&mut self, desc: PipelineDesc) -> PipelineId {
        let id = self.alloc_id();
        let handle = self.device.as_ref().and_then(|dev| {
            let vs = self.shaders.get(&desc.vertex_shader.0)?;
            let fs = self.shaders.get(&desc.fragment_shader.0)?;
            if vs.stage != ShaderStage::Vertex || fs.stage != ShaderStage::Fragment {
                return None;
            }
            let vs_handle = vs.handle.as_ref()?;
            let fs_handle = fs.handle.as_ref()?;

            let vb_descs = [sdl3::gpu::VertexBufferDescription::new()
                .with_slot(0)
                .with_pitch(desc.layout.stride)];
            let attrs: Vec<sdl3::gpu::VertexAttribute> = desc
                .layout
                .attributes
                .iter()
                .map(|attr| {
                    sdl3::gpu::VertexAttribute::new()
                        .with_location(attr.location)
                        .with_buffer_slot(0)
                        .with_offset(attr.offset)
                        .with_format(map_vertex_format(attr.format))
                })
                .collect();

            let color_targets = [sdl3::gpu::ColorTargetDescription::new()
                .with_format(self.swapchain_format)
                .with_blend_state(
                    sdl3::gpu::ColorTargetBlendState::new()
                        .with_enable_blend(desc.blend_enabled)
                        .with_src_color_blendfactor(map_blend_factor(desc.src_blend))
                        .with_dst_color_blendfactor(map_blend_factor(desc.dst_blend))
                        .with_color_blend_op(sdl3::gpu::BlendOp::Add)
                        .with_src_alpha_blendfactor(map_blend_factor(desc.src_blend))
                        .with_dst_alpha_blendfactor(map_blend_factor(desc.dst_blend))
                        .with_alpha_blend_op(sdl3::gpu::BlendOp::Add),
                )];

            let vertex_input = sdl3::gpu::VertexInputState::new()
                .with_vertex_buffer_descriptions(&vb_descs)
                .with_vertex_attributes(&attrs);

            let rasterizer = sdl3::gpu::RasterizerState::new().with_cull_mode(map_cull_mode(desc.cull));
            let depth_stencil = sdl3::gpu::DepthStencilState::new()
                .with_enable_depth_test(desc.depth_test)
                .with_enable_depth_write(desc.depth_write)
                .with_compare_op(map_compare_op(desc.depth_op));
            let target_info = sdl3::gpu::GraphicsPipelineTargetInfo::new()
                .with_color_target_descriptions(&color_targets)
                .with_has_depth_stencil_target(true)
                .with_depth_stencil_format(self.depth_format);

            match dev
                .create_graphics_pipeline()
                .with_vertex_shader(vs_handle)
                .with_fragment_shader(fs_handle)
                .with_primitive_type(map_topology(desc.topology))
                .with_rasterizer_state(rasterizer)
                .with_depth_stencil_state(depth_stencil)
                .with_vertex_input_state(vertex_input)
                .with_target_info(target_info)
                .build()
            {
                Ok(p) => Some(p),
                Err(e) => {
                    eprintln!("sdl3-gpu: create_graphics_pipeline failed: {e}");
                    None
                }
            }
        });

        self.pipelines.insert(
            id,
            PipelineRecord {
                _desc: desc,
                handle,
            },
        );
        PipelineId(id)
    }

    fn clear_color(&mut self, rgba: [f32; 4]) {
        self.clear_color = rgba;
    }

    fn clear_depth_stencil(&mut self, depth: f32, stencil: u8) {
        self.clear_depth = depth;
        self.clear_stencil = stencil;
    }

    fn set_viewport(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        min_depth: f32,
        max_depth: f32,
    ) {
        self.viewport = [x, y, width, height, min_depth, max_depth];
    }

    fn set_scissor(&mut self, x: i32, y: i32, width: u32, height: u32) {
        self.scissor = (x, y, width, height);
    }

    fn draw(&mut self, call: &DrawCall) {
        self.pending_draws.push(call.clone());
    }

    fn present(&mut self) {
        let t0 = std::time::Instant::now();
        let tex_uploads = std::mem::take(&mut self.pending_texture_uploads);
        let buf_uploads = std::mem::take(&mut self.pending_buffer_uploads);
        let draws = std::mem::take(&mut self.pending_draws);
        let n_tex = tex_uploads.len();
        let b_tex: usize = tex_uploads.iter().map(|u| u.data.len()).sum();
        let n_buf = buf_uploads.len();
        let n_draw = draws.len();
        let mut copy_us: u128 = 0;
        let mut acquire_us: u128 = 0;
        let mut submit_us: u128 = 0;

        if let Some(dev) = self.device.as_ref()
            && self.swapchain_claimed
            && !self.window_raw.is_null()
            && let Ok(cmd) = dev.acquire_command_buffer()
        {
            let tc0 = std::time::Instant::now();
            // 1. Copy pass: pack all staged buffer & texture uploads into one reusable TransferBuffer.
            if !tex_uploads.is_empty() || !buf_uploads.is_empty() {
                let mut total_bytes: u32 = 0;
                let mut buf_plan: Vec<(usize, u32, u32)> = Vec::with_capacity(buf_uploads.len());
                for (i, upload) in buf_uploads.iter().enumerate() {
                    let Some(buf_rec) = self.buffers.get(&upload.buffer_id) else {
                        continue;
                    };
                    if buf_rec.handle.is_none() {
                        continue;
                    }
                    let len = upload
                        .data
                        .len()
                        .min(buf_rec.size.saturating_sub(upload.offset as usize));
                    if len == 0 {
                        continue;
                    }
                    let off = (total_bytes + 15) & !15;
                    total_bytes = off.saturating_add(len as u32);
                    buf_plan.push((i, off, len as u32));
                }
                let mut tex_plan: Vec<(usize, u32, u32, u32, u32)> =
                    Vec::with_capacity(tex_uploads.len());
                for (i, upload) in tex_uploads.iter().enumerate() {
                    let Some(tex_rec) = self.textures.get(&upload.texture_id) else {
                        continue;
                    };
                    if tex_rec.handle.is_none() || upload.data.is_empty() {
                        continue;
                    }
                    let w = (tex_rec.desc.width >> upload.mip_level).max(1);
                    let h = (tex_rec.desc.height >> upload.mip_level).max(1);
                    let len = upload.data.len() as u32;
                    let off = (total_bytes + 15) & !15;
                    total_bytes = off.saturating_add(len);
                    tex_plan.push((i, off, len, w, h));
                }

                if total_bytes > 0 {
                    let need_realloc = self
                        .upload_xfer
                        .as_ref()
                        .is_none_or(|(cap, _)| *cap < total_bytes);
                    if need_realloc {
                        let new_cap = total_bytes.max(2 * 1024 * 1024).next_power_of_two();
                        self.upload_xfer = dev
                            .create_transfer_buffer()
                            .with_usage(TransferBufferUsage::UPLOAD)
                            .with_size(new_cap)
                            .build()
                            .ok()
                            .map(|tb| (new_cap, tb));
                    }

                    if let Some((_, ref xfer)) = self.upload_xfer
                        && let Ok(copy_pass) = dev.begin_copy_pass(&cmd)
                    {
                        {
                            let mut map = xfer.map::<u8>(dev, true);
                            let dst = map.mem_mut();
                            for &(i, off, len) in &buf_plan {
                                let o = off as usize;
                                let l = len as usize;
                                dst[o..o + l].copy_from_slice(&buf_uploads[i].data[..l]);
                            }
                            for &(i, off, len, _, _) in &tex_plan {
                                let o = off as usize;
                                let l = len as usize;
                                dst[o..o + l].copy_from_slice(&tex_uploads[i].data[..l]);
                            }
                            map.unmap();
                        }

                        for &(i, off, len) in &buf_plan {
                            let upload = &buf_uploads[i];
                            if let Some(dst_buf) =
                                self.buffers.get(&upload.buffer_id).and_then(|r| r.handle.as_ref())
                            {
                                copy_pass.upload_to_gpu_buffer(
                                    TransferBufferLocation::new()
                                        .with_transfer_buffer(xfer)
                                        .with_offset(off),
                                    BufferRegion::new()
                                        .with_buffer(dst_buf)
                                        .with_offset(upload.offset)
                                        .with_size(len),
                                    false,
                                );
                            }
                        }

                        for &(i, off, _len, w, h) in &tex_plan {
                            let upload = &tex_uploads[i];
                            if let Some(dst_tex) =
                                self.textures.get(&upload.texture_id).and_then(|r| r.handle.as_ref())
                            {
                                copy_pass.upload_to_gpu_texture(
                                    TextureTransferInfo::new()
                                        .with_transfer_buffer(xfer)
                                        .with_offset(off),
                                    TextureRegion::new()
                                        .with_texture(dst_tex)
                                        .with_mip_level(upload.mip_level)
                                        .with_width(w)
                                        .with_height(h)
                                        .with_depth(1),
                                    false,
                                );
                            }
                        }

                        dev.end_copy_pass(copy_pass);
                    }
                }
            }

            copy_us = tc0.elapsed().as_micros();
            // 2. Render pass: acquire swapchain texture, clear, replay draws, submit.
            let ta0 = std::time::Instant::now();
            let mut raw_swapchain: *mut sdl3::sys::gpu::SDL_GPUTexture = std::ptr::null_mut();
            let mut sw_w: u32 = 0;
            let mut sw_h: u32 = 0;
            let acquired = unsafe {
                sdl3::sys::gpu::SDL_WaitAndAcquireGPUSwapchainTexture(
                    cmd.raw(),
                    self.window_raw,
                    &mut raw_swapchain,
                    &mut sw_w,
                    &mut sw_h,
                )
            };
            acquire_us = ta0.elapsed().as_micros();
            if acquired && !raw_swapchain.is_null() {
                let next_frame = self.frame_count.saturating_add(1);
                let dump_cfg = parse_dump_frame_config().filter(|(f, _)| *f == next_frame);
                let dump_tex = if dump_cfg.is_some() {
                    let info = TextureCreateInfo::new()
                        .with_type(TextureType::_2D)
                        .with_format(self.swapchain_format)
                        .with_usage(TextureUsage::COLOR_TARGET | TextureUsage::SAMPLER)
                        .with_width(sw_w.max(1))
                        .with_height(sw_h.max(1))
                        .with_layer_count_or_depth(1)
                        .with_num_levels(1)
                        .with_sample_count(SampleCount::NoMultiSampling);
                    dev.create_texture(info).ok()
                } else {
                    None
                };
                let render_target_ptr = dump_tex
                    .as_ref()
                    .map_or(raw_swapchain, |t| t.raw());

                let target_info = sdl3::sys::gpu::SDL_GPUColorTargetInfo {
                    texture: render_target_ptr,
                    mip_level: 0,
                    layer_or_depth_plane: 0,
                    clear_color: sdl3::sys::pixels::SDL_FColor {
                        r: self.clear_color[0],
                        g: self.clear_color[1],
                        b: self.clear_color[2],
                        a: self.clear_color[3],
                    },
                    load_op: sdl3::sys::gpu::SDL_GPULoadOp::CLEAR,
                    store_op: sdl3::sys::gpu::SDL_GPUStoreOp::STORE,
                    resolve_texture: std::ptr::null_mut(),
                    resolve_mip_level: 0,
                    resolve_layer: 0,
                    cycle: false,
                    cycle_resolve_texture: false,
                    ..Default::default()
                };
                let need_depth_resize = self
                    .depth_texture
                    .as_ref()
                    .is_none_or(|(dw, dh, _)| *dw != sw_w.max(1) || *dh != sw_h.max(1));
                if need_depth_resize {
                    let info = TextureCreateInfo::new()
                        .with_type(TextureType::_2D)
                        .with_format(self.depth_format)
                        .with_usage(TextureUsage::DEPTH_STENCIL_TARGET)
                        .with_width(sw_w.max(1))
                        .with_height(sw_h.max(1))
                        .with_layer_count_or_depth(1)
                        .with_num_levels(1)
                        .with_sample_count(SampleCount::NoMultiSampling);
                    self.depth_texture = dev
                        .create_texture(info)
                        .ok()
                        .map(|t| (sw_w.max(1), sw_h.max(1), t));
                }
                let depth_target_opt = self.depth_texture.as_ref().map(|(_, _, dtex)| {
                    sdl3::sys::gpu::SDL_GPUDepthStencilTargetInfo {
                        texture: dtex.raw(),
                        clear_depth: self.clear_depth,
                        load_op: sdl3::sys::gpu::SDL_GPULoadOp::CLEAR,
                        store_op: sdl3::sys::gpu::SDL_GPUStoreOp::DONT_CARE,
                        stencil_load_op: sdl3::sys::gpu::SDL_GPULoadOp::CLEAR,
                        stencil_store_op: sdl3::sys::gpu::SDL_GPUStoreOp::DONT_CARE,
                        cycle: true,
                        clear_stencil: self.clear_stencil,
                        ..Default::default()
                    }
                });
                let depth_target_ptr = depth_target_opt
                    .as_ref()
                    .map_or(std::ptr::null(), |dt| dt as *const _);
                let raw_pass = unsafe {
                    sdl3::sys::gpu::SDL_BeginGPURenderPass(
                        cmd.raw(),
                        &target_info,
                        1,
                        depth_target_ptr,
                    )
                };
                if !raw_pass.is_null() {
                    let target_aspect = {
                        let base_w = self.viewport[2];
                        let base_h = self.viewport[3];
                        if base_w > 1.0 && base_h > 1.0 {
                            base_w / base_h
                        } else {
                            4.0 / 3.0
                        }
                    };
                    let (vp_x, vp_y, vp_w, vp_h) =
                        compute_aspect_fit_viewport(sw_w, sw_h, target_aspect);
                    let vp = sdl3::sys::gpu::SDL_GPUViewport {
                        x: vp_x,
                        y: vp_y,
                        w: vp_w.max(1.0),
                        h: vp_h.max(1.0),
                        min_depth: self.viewport[4],
                        max_depth: self.viewport[5],
                    };
                    unsafe {
                        sdl3::sys::gpu::SDL_SetGPUViewport(raw_pass, &vp);
                    }
                    let sc = sdl3::sys::rect::SDL_Rect {
                        x: vp_x.round() as i32,
                        y: vp_y.round() as i32,
                        w: vp_w.round().max(1.0) as i32,
                        h: vp_h.round().max(1.0) as i32,
                    };
                    unsafe {
                        sdl3::sys::gpu::SDL_SetGPUScissor(raw_pass, &sc);
                    }

                    for call in &draws {
                        let Some(pipe_rec) = self.pipelines.get(&call.pipeline.0) else {
                            continue;
                        };
                        let Some(pipe_handle) = pipe_rec.handle.as_ref() else {
                            continue;
                        };
                        let Some(vb_rec) = self.buffers.get(&call.vertex_buffer.0) else {
                            continue;
                        };
                        let Some(vb_handle) = vb_rec.handle.as_ref() else {
                            continue;
                        };
                        unsafe {
                            sdl3::sys::gpu::SDL_BindGPUGraphicsPipeline(
                                raw_pass,
                                pipe_handle.raw(),
                            );
                            let vb_binding = sdl3::sys::gpu::SDL_GPUBufferBinding {
                                buffer: vb_handle.raw(),
                                offset: 0,
                            };
                            sdl3::sys::gpu::SDL_BindGPUVertexBuffers(raw_pass, 0, &vb_binding, 1);
                        }

                        if !call.textures.is_empty()
                            && let Some(sampler) = self.default_sampler.as_ref()
                        {
                            let bindings: Vec<sdl3::sys::gpu::SDL_GPUTextureSamplerBinding> = call
                                .textures
                                .iter()
                                .filter_map(|tid| {
                                    let tex = self.textures.get(&tid.0)?.handle.as_ref()?;
                                    Some(sdl3::sys::gpu::SDL_GPUTextureSamplerBinding {
                                        texture: tex.raw(),
                                        sampler: sampler.raw(),
                                    })
                                })
                                .collect();
                            if !bindings.is_empty() {
                                unsafe {
                                    sdl3::sys::gpu::SDL_BindGPUFragmentSamplers(
                                        raw_pass,
                                        0,
                                        bindings.as_ptr(),
                                        bindings.len() as u32,
                                    );
                                }
                            }
                        }

                        if !call.uniform_bytes.is_empty() {
                            unsafe {
                                sdl3::sys::gpu::SDL_PushGPUVertexUniformData(
                                    cmd.raw(),
                                    0,
                                    call.uniform_bytes.as_ptr() as *const std::ffi::c_void,
                                    call.uniform_bytes.len() as u32,
                                );
                                sdl3::sys::gpu::SDL_PushGPUFragmentUniformData(
                                    cmd.raw(),
                                    0,
                                    call.uniform_bytes.as_ptr() as *const std::ffi::c_void,
                                    call.uniform_bytes.len() as u32,
                                );
                            }
                        }

                        if let Some(ib_id) = call.index_buffer
                            && let Some(ib_rec) = self.buffers.get(&ib_id.0)
                            && let Some(ib_handle) = ib_rec.handle.as_ref()
                            && call.index_count > 0
                        {
                            let ib_binding = sdl3::sys::gpu::SDL_GPUBufferBinding {
                                buffer: ib_handle.raw(),
                                offset: 0,
                            };
                            unsafe {
                                sdl3::sys::gpu::SDL_BindGPUIndexBuffer(
                                    raw_pass,
                                    &ib_binding,
                                    IndexElementSize::_32BIT,
                                );
                                sdl3::sys::gpu::SDL_DrawGPUIndexedPrimitives(
                                    raw_pass,
                                    call.index_count,
                                    1,
                                    call.first_index,
                                    call.first_vertex as i32,
                                    0,
                                );
                            }
                        } else if call.vertex_count > 0 {
                            unsafe {
                                sdl3::sys::gpu::SDL_DrawGPUPrimitives(
                                    raw_pass,
                                    call.vertex_count,
                                    1,
                                    call.first_vertex,
                                    0,
                                );
                            }
                        }
                    }

                    unsafe {
                        sdl3::sys::gpu::SDL_EndGPURenderPass(raw_pass);
                    }
                }

                if let (Some((_, dump_path)), Some(off_tex)) = (dump_cfg, dump_tex) {
                    let byte_len = (sw_w.max(1) as usize)
                        .saturating_mul(sw_h.max(1) as usize)
                        .saturating_mul(4);
                    let dl_info = sdl3::sys::gpu::SDL_GPUTransferBufferCreateInfo {
                        usage: sdl3::sys::gpu::SDL_GPUTransferBufferUsage::DOWNLOAD,
                        size: byte_len as u32,
                        props: sdl3::sys::properties::SDL_PropertiesID(0),
                    };
                    let dl_buf =
                        unsafe { sdl3::sys::gpu::SDL_CreateGPUTransferBuffer(dev.raw(), &dl_info) };
                    let raw_copy = unsafe { sdl3::sys::gpu::SDL_BeginGPUCopyPass(cmd.raw()) };
                    if !raw_copy.is_null() {
                        let src_loc = sdl3::sys::gpu::SDL_GPUTextureLocation {
                            texture: off_tex.raw(),
                            mip_level: 0,
                            layer: 0,
                            x: 0,
                            y: 0,
                            z: 0,
                        };
                        let dst_loc = sdl3::sys::gpu::SDL_GPUTextureLocation {
                            texture: raw_swapchain,
                            mip_level: 0,
                            layer: 0,
                            x: 0,
                            y: 0,
                            z: 0,
                        };
                        unsafe {
                            sdl3::sys::gpu::SDL_CopyGPUTextureToTexture(
                                raw_copy,
                                &src_loc,
                                &dst_loc,
                                sw_w.max(1),
                                sw_h.max(1),
                                1,
                                false,
                            );
                        }
                        if !dl_buf.is_null() {
                            let src_reg = sdl3::sys::gpu::SDL_GPUTextureRegion {
                                texture: off_tex.raw(),
                                mip_level: 0,
                                layer: 0,
                                x: 0,
                                y: 0,
                                z: 0,
                                w: sw_w.max(1),
                                h: sw_h.max(1),
                                d: 1,
                            };
                            let dst_info = sdl3::sys::gpu::SDL_GPUTextureTransferInfo {
                                transfer_buffer: dl_buf,
                                offset: 0,
                                pixels_per_row: sw_w.max(1),
                                rows_per_layer: sw_h.max(1),
                            };
                            unsafe {
                                sdl3::sys::gpu::SDL_DownloadFromGPUTexture(
                                    raw_copy, &src_reg, &dst_info,
                                );
                            }
                        }
                        unsafe {
                            sdl3::sys::gpu::SDL_EndGPUCopyPass(raw_copy);
                        }
                    }
                    let ts0 = std::time::Instant::now();
                    let fence = unsafe { sdl3::sys::gpu::SDL_SubmitGPUCommandBufferAndAcquireFence(cmd.raw()) };
                    let _ = ts0.elapsed().as_micros();
                    if !fence.is_null() {
                        unsafe {
                            sdl3::sys::gpu::SDL_WaitForGPUFences(dev.raw(), true, &fence, 1);
                            sdl3::sys::gpu::SDL_ReleaseGPUFence(dev.raw(), fence);
                        }
                    }
                    if !dl_buf.is_null() {
                        let mapped = unsafe {
                            sdl3::sys::gpu::SDL_MapGPUTransferBuffer(dev.raw(), dl_buf, false)
                        };
                        if !mapped.is_null() {
                            let slice = unsafe {
                                std::slice::from_raw_parts(mapped as *const u8, byte_len)
                            };
                            let is_bgra = matches!(
                                self.swapchain_format,
                                SdlTextureFormat::B8g8r8a8Unorm
                                    | SdlTextureFormat::B8g8r8a8UnormSrgb
                            );
                            write_dump_ppm(
                                &dump_path,
                                next_frame,
                                sw_w.max(1),
                                sw_h.max(1),
                                slice,
                                is_bgra,
                            );
                            unsafe {
                                sdl3::sys::gpu::SDL_UnmapGPUTransferBuffer(dev.raw(), dl_buf);
                            }
                        }
                        unsafe {
                            sdl3::sys::gpu::SDL_ReleaseGPUTransferBuffer(dev.raw(), dl_buf);
                        }
                    }
                    // Already submitted via fence above; skip the default cmd.submit().
                    drop(off_tex);
                    // Update frame_count & release transient buffers before returning early.
                    for call in &draws {
                        self.buffers.remove(&call.vertex_buffer.0);
                        if let Some(ib_id) = call.index_buffer {
                            self.buffers.remove(&ib_id.0);
                        }
                    }
                    self.frame_count = self.frame_count.saturating_add(1);
                    return;
                }
            }

            let ts0 = std::time::Instant::now();
            let _ = cmd.submit();
            submit_us = ts0.elapsed().as_micros();
        }
        {
            use std::sync::atomic::{AtomicU64, Ordering};
            static LAST_NS: AtomicU64 = AtomicU64::new(0);
            static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            static SUM_PRESENT: AtomicU64 = AtomicU64::new(0);
            static SUM_COPY: AtomicU64 = AtomicU64::new(0);
            static SUM_ACQ: AtomicU64 = AtomicU64::new(0);
            static SUM_SUB: AtomicU64 = AtomicU64::new(0);
            static SUM_TEX: AtomicU64 = AtomicU64::new(0);
            static SUM_BTEX: AtomicU64 = AtomicU64::new(0);
            static SUM_BUF: AtomicU64 = AtomicU64::new(0);
            static SUM_DRAW: AtomicU64 = AtomicU64::new(0);
            static CNT: AtomicU64 = AtomicU64::new(0);
            let pres_us = t0.elapsed().as_micros() as u64;
            SUM_PRESENT.fetch_add(pres_us, Ordering::Relaxed);
            SUM_COPY.fetch_add(copy_us as u64, Ordering::Relaxed);
            SUM_ACQ.fetch_add(acquire_us as u64, Ordering::Relaxed);
            SUM_SUB.fetch_add(submit_us as u64, Ordering::Relaxed);
            SUM_TEX.fetch_add(n_tex as u64, Ordering::Relaxed);
            SUM_BTEX.fetch_add(b_tex as u64, Ordering::Relaxed);
            SUM_BUF.fetch_add(n_buf as u64, Ordering::Relaxed);
            SUM_DRAW.fetch_add(n_draw as u64, Ordering::Relaxed);
            let c = CNT.fetch_add(1, Ordering::Relaxed) + 1;
            if c % 30 == 0 && std::env::var_os("B3_PERF").is_some() {
                let ep = EPOCH.get_or_init(std::time::Instant::now);
                let now = ep.elapsed().as_nanos() as u64;
                let prev = LAST_NS.swap(now, Ordering::Relaxed);
                let dt_ms = if prev == 0 { 1.0 } else { (now - prev) as f64 / 1_000_000.0 };
                let fps = 30_000.0 / dt_ms.max(0.001);
                let sp = SUM_PRESENT.swap(0, Ordering::Relaxed) as f64 / 30_000.0;
                let sc = SUM_COPY.swap(0, Ordering::Relaxed) as f64 / 30_000.0;
                let sa = SUM_ACQ.swap(0, Ordering::Relaxed) as f64 / 30_000.0;
                let ss = SUM_SUB.swap(0, Ordering::Relaxed) as f64 / 30_000.0;
                let st = SUM_TEX.swap(0, Ordering::Relaxed);
                let sbt = SUM_BTEX.swap(0, Ordering::Relaxed) / 1024;
                let sb = SUM_BUF.swap(0, Ordering::Relaxed);
                let sd = SUM_DRAW.swap(0, Ordering::Relaxed);
                eprintln!(
                    "PERF f={c} fps={fps:.1} frame_ms={:.1} present_ms={sp:.2} (copy={sc:.2} acq={sa:.2} sub={ss:.2}) tex={st}({sbt}KB) buf={sb} draws={sd} live_tex={} live_buf={}",
                    dt_ms / 30.0,
                    self.textures.len(),
                    self.buffers.len(),
                );
            }
        }

        // Release transient per-frame vertex/index buffers after command submission.
        for call in &draws {
            self.buffers.remove(&call.vertex_buffer.0);
            if let Some(ib_id) = call.index_buffer {
                self.buffers.remove(&ib_id.0);
            }
        }

        self.frame_count = self.frame_count.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_fit_viewport_pillarboxes_and_letterboxes() {
        // Exact 4:3 fills window.
        let (x, y, w, h) = compute_aspect_fit_viewport(640, 480, 4.0 / 3.0);
        assert!((x - 0.0).abs() < 0.01 && (y - 0.0).abs() < 0.01);
        assert!((w - 640.0).abs() < 0.01 && (h - 480.0).abs() < 0.01);

        // 16:9 (1280x720) pillarboxes to 960x720 centered at x=160.
        let (x, y, w, h) = compute_aspect_fit_viewport(1280, 720, 4.0 / 3.0);
        assert!((x - 160.0).abs() < 0.01 && (y - 0.0).abs() < 0.01);
        assert!((w - 960.0).abs() < 0.01 && (h - 720.0).abs() < 0.01);

        // Tall (640x960) letterboxes to 640x480 centered at y=240.
        let (x, y, w, h) = compute_aspect_fit_viewport(640, 960, 4.0 / 3.0);
        assert!((x - 0.0).abs() < 0.01 && (y - 240.0).abs() < 0.01);
        assert!((w - 640.0).abs() < 0.01 && (h - 480.0).abs() < 0.01);
    }
}
