//! SDL3 GPU device wrapper implementing [`GpuDevice`].
//!
//! Shader format selection (`MSL` vs `SPIRV`) is queried dynamically at runtime via
//! `SDL_GetGPUShaderFormats` with no OS-specific conditional compilation.

use std::collections::{BTreeMap, HashMap};
use std::ffi::CString;

use b3_platform::{
    AddressMode, BlendFactor, BufferId, ColorTarget, CompareOp, CullMode, DrawCall, GpuDevice,
    MipFilter, PipelineDesc, PipelineId, PrimitiveTopology, SamplerDesc, ShaderFormatCap, ShaderId,
    ShaderStage, TextureDesc, TextureFormat, TextureId, VertexFormat,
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

use crate::shader_compiler::{CompiledShaderArtifact, NagaShaderCompiler};

struct TextureRecord {
    desc: TextureDesc,
    handle: Option<Texture<'static>>,
    depth: Vec<Texture<'static>>,
}

/// Draw ranges and clears must stay in guest order. A later pass may sample an
/// earlier pass, or resume a color/depth pair after updating another texture.
#[derive(Debug)]
struct PendingPass {
    target: Option<ColorTarget>,
    draws: std::ops::Range<usize>,
    color: Option<[f32; 4]>,
    depth_stencil: Option<(f32, u8)>,
    viewport: [f32; 6],
}

fn attachment_bounds(width: u32, height: u32, viewport: [f32; 6]) -> (f32, f32, f32, f32) {
    let [x, y, w, h, _, _] = viewport;
    let (width, height) = (width as f32, height as f32);
    // Small environment and filter targets retain a display-sized guest
    // viewport. The menu instead uses a subrectangle inside the back buffer.
    if w > 0. && h > 0. && x >= 0. && y >= 0. && x + w <= width && y + h <= height {
        (x, y, w, h)
    } else {
        (0., 0., width, height)
    }
}

fn pending_pass(
    passes: &mut Vec<PendingPass>,
    target: Option<ColorTarget>,
    viewport: [f32; 6],
    draw_count: usize,
    clear: bool,
) -> &mut PendingPass {
    let start = passes.last().is_none_or(|pass| {
        pass.target != target || (!pass.draws.is_empty() && (clear || pass.viewport != viewport))
    });
    if start {
        let first = !passes.iter().any(|pass| pass.target == target);
        passes.push(PendingPass {
            target,
            draws: draw_count..draw_count,
            color: first.then_some([0.0, 0.0, 0.0, 1.0]),
            depth_stencil: first.then_some((1.0, 0)),
            viewport,
        });
    }
    let pass = passes.last_mut().unwrap();
    pass.viewport = viewport;
    pass
}

fn depth_attachment(
    dev: &Device,
    format: SdlTextureFormat,
    width: u32,
    height: u32,
) -> Option<Texture<'static>> {
    let info = TextureCreateInfo::new()
        .with_type(TextureType::_2D)
        .with_format(format)
        .with_usage(TextureUsage::DEPTH_STENCIL_TARGET)
        .with_width(width.max(1))
        .with_height(height.max(1))
        .with_layer_count_or_depth(1)
        .with_num_levels(1)
        .with_sample_count(SampleCount::NoMultiSampling);
    dev.create_texture(info).ok()
}

/// The bridge submits transient vertex and index ranges. Stage them together
/// so one cycled upload serves every draw without creating a buffer per mesh.
#[derive(Default)]
struct GeometryStream {
    bytes: Vec<u8>,
    ranges: HashMap<BufferId, std::ops::Range<usize>>,
}

impl GeometryStream {
    fn allocate(&mut self, id: BufferId, size: usize) {
        let Some(start) = self.bytes.len().checked_next_multiple_of(16) else {
            return;
        };
        let Some(end) = start.checked_add(size) else {
            return;
        };
        if size == 0 || end > u32::MAX as usize {
            return;
        }
        self.bytes.resize(end, 0);
        self.ranges.insert(id, start..end);
    }

    fn write(&mut self, id: BufferId, offset: usize, data: &[u8]) {
        if let Some(range) = self.ranges.get(&id)
            && let Some(dest) = self.bytes[range.clone()].get_mut(offset..)
        {
            let n = data.len().min(dest.len());
            dest[..n].copy_from_slice(&data[..n]);
        }
    }

    fn offset(&self, id: BufferId) -> Option<u32> {
        self.ranges.get(&id).map(|range| range.start as u32)
    }

    fn release(&mut self, id: BufferId) {
        self.ranges.remove(&id);
        if self.ranges.is_empty() {
            self.bytes.clear();
        }
    }
}

struct ShaderRecord {
    stage: ShaderStage,
    handle: Option<Shader>,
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

/// Keep timings local to the device. Averages can hide an occasional hitch,
/// so report the worst and 95th percentile presentation intervals as well.
#[derive(Default)]
struct PerfWindow {
    previous: Option<std::time::Instant>,
    frame_us: [u64; 30],
    times_us: [u128; 4],
    textures: usize,
    texture_bytes: usize,
    buffers: usize,
    geometry_bytes: u64,
    draws: usize,
}

impl PerfWindow {
    fn record_interval(
        &mut self,
        frame: u64,
        start: std::time::Instant,
        now: std::time::Instant,
    ) -> Option<[f64; 3]> {
        let previous = self.previous.replace(now).unwrap_or(start);
        let slot = ((frame - 1) % 30) as usize;
        self.frame_us[slot] = now.duration_since(previous).as_micros() as u64;
        if slot != 29 {
            return None;
        }
        self.frame_us.sort_unstable();
        Some([
            self.frame_us.iter().sum::<u64>() as f64 / 30_000.0,
            self.frame_us[28] as f64 / 1000.0,
            self.frame_us[29] as f64 / 1000.0,
        ])
    }
}

/// `SDL_GPU` device implementation with dynamic shader format negotiation and graceful
/// headless/dummy fallback when no hardware GPU driver is available.
pub struct Sdl3GpuDevice {
    device: Option<Device>,
    window_raw: *mut sdl3::sys::video::SDL_Window,
    default_sampler: Option<Sampler>,
    samplers: HashMap<SamplerDesc, Option<Sampler>>,
    shader_cap: ShaderFormatCap,
    compiler: NagaShaderCompiler,
    next_id: u64,
    textures: BTreeMap<u64, TextureRecord>,
    geometry: GeometryStream,
    geometry_buffer: Option<(u32, Buffer)>,
    shaders: BTreeMap<u64, ShaderRecord>,
    pipelines: BTreeMap<u64, PipelineRecord>,
    pending_texture_uploads: Vec<PendingTextureUpload>,
    pending_draws: Vec<DrawCall>,
    upload_xfer: Option<(u32, TransferBuffer)>,
    render_target: Option<ColorTarget>,
    pending_passes: Vec<PendingPass>,
    viewport: [f32; 6],
    scissor: (i32, i32, u32, u32),
    swapchain_claimed: bool,
    swapchain_format: SdlTextureFormat,
    depth_format: SdlTextureFormat,
    depth_texture: Option<(u32, u32, Texture<'static>)>,
    frame_count: u64,
    perf: Option<PerfWindow>,
}

fn create_stage_sampler(dev: &Device, desc: SamplerDesc) -> Option<Sampler> {
    use sdl3::gpu::{Filter, SamplerAddressMode, SamplerMipmapMode};
    let filter = |linear| {
        if linear {
            Filter::Linear
        } else {
            Filter::Nearest
        }
    };
    let [u, v, w] = desc.address.map(|mode| match mode {
        AddressMode::Repeat => SamplerAddressMode::Repeat,
        AddressMode::Mirror => SamplerAddressMode::MirroredRepeat,
        AddressMode::Clamp => SamplerAddressMode::ClampToEdge,
    });
    let mip = match desc.mip_filter {
        MipFilter::Linear => SamplerMipmapMode::Linear,
        _ => SamplerMipmapMode::Nearest,
    };
    let info = SamplerCreateInfo::new()
        .with_address_mode_u(u)
        .with_address_mode_v(v)
        .with_address_mode_w(w)
        .with_min_filter(filter(desc.linear_min))
        .with_mag_filter(filter(desc.linear_mag))
        .with_mipmap_mode(mip)
        .with_max_lod(if desc.mip_filter == MipFilter::Disabled {
            0.0
        } else {
            16.0
        })
        .with_mip_lod_bias(f32::from_bits(desc.lod_bias_bits))
        .with_enable_anisotropy(desc.max_anisotropy > 1)
        .with_max_anisotropy(f32::from(desc.max_anisotropy.max(1)));
    dev.create_sampler(info)
        .map_err(|err| eprintln!("sdl3-gpu: sampler creation failed: {err}"))
        .ok()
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
            samplers: HashMap::new(),
            shader_cap,
            compiler: NagaShaderCompiler::new(),
            next_id: 1,
            textures: BTreeMap::new(),
            geometry: GeometryStream::default(),
            geometry_buffer: None,
            shaders: BTreeMap::new(),
            pipelines: BTreeMap::new(),
            pending_texture_uploads: Vec::new(),
            pending_draws: Vec::new(),
            upload_xfer: None,
            render_target: None,
            pending_passes: Vec::new(),
            viewport: [0.0, 0.0, w as f32, h as f32, 0.0, 1.0],
            scissor: (0, 0, w, h),
            swapchain_claimed,
            swapchain_format,
            depth_format,
            depth_texture: None,
            frame_count: 0,
            perf: std::env::var_os("B3_PERF").map(|_| PerfWindow::default()),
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

    fn pass(&mut self, clear: bool) -> &mut PendingPass {
        pending_pass(
            &mut self.pending_passes,
            self.render_target,
            self.viewport,
            self.pending_draws.len(),
            clear,
        )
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

fn map_texture_format(format: TextureFormat, display: SdlTextureFormat) -> SdlTextureFormat {
    match format {
        TextureFormat::DisplayColor | TextureFormat::DisplayCube => display,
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
        VertexFormat::Uint => VertexElementFormat::Uint,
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
        let (kind, layers) = if desc.format == TextureFormat::DisplayCube {
            (TextureType::Cube, 6)
        } else {
            (TextureType::_2D, 1)
        };
        let handle = self.device.as_ref().and_then(|dev| {
            let usage = match desc.format {
                TextureFormat::Depth24PlusStencil8 => TextureUsage::DEPTH_STENCIL_TARGET,
                TextureFormat::DisplayColor | TextureFormat::DisplayCube => {
                    TextureUsage::COLOR_TARGET | TextureUsage::SAMPLER
                }
                _ => TextureUsage::SAMPLER,
            };
            let info = TextureCreateInfo::new()
                .with_type(kind)
                .with_format(map_texture_format(desc.format, self.swapchain_format))
                .with_usage(usage)
                .with_width(desc.width.max(1))
                .with_height(desc.height.max(1))
                .with_layer_count_or_depth(layers)
                .with_num_levels(desc.mip_levels.max(1))
                .with_sample_count(SampleCount::NoMultiSampling);
            dev.create_texture(info).ok()
        });
        let mut depth = Vec::new();
        if matches!(
            desc.format,
            TextureFormat::DisplayColor | TextureFormat::DisplayCube
        ) && let Some(dev) = &self.device
        {
            for _ in 0..layers {
                let Some(texture) =
                    depth_attachment(dev, self.depth_format, desc.width, desc.height)
                else {
                    eprintln!("sdl3-gpu: failed to allocate depth for {desc:?}");
                    break;
                };
                depth.push(texture);
            }
        }
        self.textures.insert(
            id,
            TextureRecord {
                desc,
                handle,
                depth,
            },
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
        let id = BufferId(self.alloc_id());
        self.geometry.allocate(id, size);
        id
    }

    fn upload_buffer_data(&mut self, id: BufferId, offset: usize, data: &[u8]) {
        self.geometry.write(id, offset, data);
    }

    fn destroy_buffer(&mut self, id: BufferId) {
        self.geometry.release(id);
    }

    fn create_shader_wgsl(&mut self, stage: ShaderStage, wgsl_source: &str) -> ShaderId {
        let id = self.alloc_id();
        let entry = default_entry_point(stage);
        let artifact =
            match self
                .compiler
                .compile_with_reflection(wgsl_source, stage, entry, self.shader_cap)
            {
                Ok(a) => Some(a),
                Err(e) => {
                    eprintln!("sdl3-gpu: naga compile failed ({stage:?}): {e}");
                    None
                }
            };

        let handle = self.device.as_ref().and_then(|dev| {
            let (artifact, reflection) = artifact?;
            let sdl_stage = map_shader_stage(stage);
            match artifact {
                CompiledShaderArtifact::Msl {
                    source,
                    entry_point,
                } => {
                    let c_entry = CString::new(entry_point.as_str()).ok()?;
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

    fn set_render_target(&mut self, target: Option<ColorTarget>) {
        self.render_target = target;
    }

    fn clear_color(&mut self, rgba: [f32; 4]) {
        self.pass(true).color = Some(rgba);
    }

    fn clear_depth_stencil(&mut self, depth: f32, stencil: u8) {
        self.pass(true).depth_stencil = Some((depth, stencil));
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
        if let Some(dev) = self.device.as_ref() {
            for desc in &call.samplers {
                self.samplers
                    .entry(*desc)
                    .or_insert_with(|| create_stage_sampler(dev, *desc));
            }
        }
        self.pass(false).draws.end += 1;
        self.pending_draws.push(call.clone());
    }

    fn present(&mut self) {
        let t0 = std::time::Instant::now();
        let tex_uploads = std::mem::take(&mut self.pending_texture_uploads);
        let geometry_size = self.geometry.bytes.len() as u32;
        if !self.pending_passes.iter().any(|pass| pass.target.is_none()) {
            pending_pass(
                &mut self.pending_passes,
                None,
                self.viewport,
                self.pending_draws.len(),
                false,
            );
        }
        let passes = std::mem::take(&mut self.pending_passes);
        let draws = std::mem::take(&mut self.pending_draws);
        let mut copy_us: u128 = 0;
        let mut acquire_us: u128 = 0;
        let mut submit_us: u128 = 0;

        if let Some(dev) = self.device.as_ref()
            && self.swapchain_claimed
            && !self.window_raw.is_null()
            && let Ok(cmd) = dev.acquire_command_buffer()
        {
            let mut submitted = false;
            let tc0 = std::time::Instant::now();
            // 1. Copy pass: pack all staged buffer & texture uploads into one reusable TransferBuffer.
            let mut uploaded_geometry = None;
            if !tex_uploads.is_empty() || geometry_size != 0 {
                if geometry_size != 0
                    && self
                        .geometry_buffer
                        .as_ref()
                        .is_none_or(|(cap, _)| *cap < geometry_size)
                {
                    let capacity = geometry_size
                        .checked_next_power_of_two()
                        .unwrap_or(geometry_size);
                    self.geometry_buffer = dev
                        .create_buffer()
                        .with_usage(BufferUsageFlags::VERTEX | BufferUsageFlags::INDEX)
                        .with_size(capacity)
                        .build()
                        .map_err(|e| eprintln!("sdl3-gpu: geometry allocation failed: {e}"))
                        .ok()
                        .map(|buf| (capacity, buf));
                }
                let mut total_bytes = geometry_size;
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
                            dst[..geometry_size as usize].copy_from_slice(&self.geometry.bytes);
                            for &(i, off, len, _, _) in &tex_plan {
                                let o = off as usize;
                                let l = len as usize;
                                dst[o..o + l].copy_from_slice(&tex_uploads[i].data[..l]);
                            }
                            map.unmap();
                        }

                        if let Some((_, buffer)) = &self.geometry_buffer
                            && geometry_size != 0
                        {
                            copy_pass.upload_to_gpu_buffer(
                                TransferBufferLocation::new()
                                    .with_transfer_buffer(xfer)
                                    .with_offset(0),
                                BufferRegion::new()
                                    .with_buffer(buffer)
                                    .with_offset(0)
                                    .with_size(geometry_size),
                                true,
                            );
                            uploaded_geometry = Some(buffer);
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

                let need_depth_resize = self
                    .depth_texture
                    .as_ref()
                    .is_none_or(|(dw, dh, _)| *dw != sw_w || *dh != sw_h);
                if need_depth_resize {
                    self.depth_texture = depth_attachment(dev, self.depth_format, sw_w, sw_h)
                        .map(|t| (sw_w, sw_h, t));
                }
                for pass in &passes {
                    let (target, depth, bounds) = if let Some(color_target) = pass.target {
                        let Some(rec) = self.textures.get(&color_target.texture.0) else {
                            continue;
                        };
                        let Some(color) = rec.handle.as_ref() else {
                            continue;
                        };
                        let bounds =
                            attachment_bounds(rec.desc.width, rec.desc.height, pass.viewport);
                        (
                            color.raw(),
                            rec.depth.get(color_target.layer as usize),
                            bounds,
                        )
                    } else {
                        let [_, _, w, h, _, _] = pass.viewport;
                        let aspect = if w > 1.0 && h > 1.0 { w / h } else { 4.0 / 3.0 };
                        let bounds = compute_aspect_fit_viewport(sw_w, sw_h, aspect);
                        let depth = self.depth_texture.as_ref().map(|(_, _, tex)| tex);
                        (render_target_ptr, depth, bounds)
                    };
                    use sdl3::sys::gpu::{SDL_GPULoadOp as Load, SDL_GPUStoreOp as Store};
                    let [r, g, b, a] = pass.color.unwrap_or_default();
                    let target_info = sdl3::sys::gpu::SDL_GPUColorTargetInfo {
                        texture: target,
                        layer_or_depth_plane: pass.target.map_or(0, |t| t.layer),
                        clear_color: sdl3::sys::pixels::SDL_FColor { r, g, b, a },
                        load_op: if pass.color.is_some() {
                            Load::CLEAR
                        } else {
                            Load::LOAD
                        },
                        store_op: Store::STORE,
                        ..Default::default()
                    };
                    let depth_target_opt = depth.map(|dtex| {
                        let (clear_depth, clear_stencil) = pass.depth_stencil.unwrap_or((1.0, 0));
                        let load = if pass.depth_stencil.is_some() {
                            Load::CLEAR
                        } else {
                            Load::LOAD
                        };
                        sdl3::sys::gpu::SDL_GPUDepthStencilTargetInfo {
                            texture: dtex.raw(),
                            clear_depth,
                            clear_stencil,
                            load_op: load,
                            store_op: Store::STORE,
                            stencil_load_op: load,
                            stencil_store_op: Store::STORE,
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
                    if raw_pass.is_null() {
                        continue;
                    }
                    let (vp_x, vp_y, vp_w, vp_h) = bounds;
                    let vp = sdl3::sys::gpu::SDL_GPUViewport {
                        x: vp_x,
                        y: vp_y,
                        w: vp_w.max(1.0),
                        h: vp_h.max(1.0),
                        min_depth: pass.viewport[4],
                        max_depth: pass.viewport[5],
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

                    for call in &draws[pass.draws.clone()] {
                        let Some(pipe_rec) = self.pipelines.get(&call.pipeline.0) else {
                            continue;
                        };
                        let Some(pipe_handle) = pipe_rec.handle.as_ref() else {
                            continue;
                        };
                        let (Some(vb_offset), Some(buffer)) =
                            (self.geometry.offset(call.vertex_buffer), uploaded_geometry)
                        else {
                            continue;
                        };
                        unsafe {
                            sdl3::sys::gpu::SDL_BindGPUGraphicsPipeline(
                                raw_pass,
                                pipe_handle.raw(),
                            );
                            let vb_binding = sdl3::sys::gpu::SDL_GPUBufferBinding {
                                buffer: buffer.raw(),
                                offset: vb_offset,
                            };
                            sdl3::sys::gpu::SDL_BindGPUVertexBuffers(raw_pass, 0, &vb_binding, 1);
                        }

                        if !call.textures.is_empty()
                            && let Some(default) = self.default_sampler.as_ref()
                        {
                            let bindings: Vec<sdl3::sys::gpu::SDL_GPUTextureSamplerBinding> = call
                                .textures
                                .iter()
                                .enumerate()
                                .filter_map(|(slot, tid)| {
                                    let tex = self.textures.get(&tid.0)?.handle.as_ref()?;
                                    let sampler = call
                                        .samplers
                                        .get(slot)
                                        .and_then(|desc| self.samplers.get(desc)?.as_ref())
                                        .unwrap_or(default);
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
                            && let Some(ib_offset) = self.geometry.offset(ib_id)
                            && call.index_count > 0
                        {
                            let ib_binding = sdl3::sys::gpu::SDL_GPUBufferBinding {
                                buffer: buffer.raw(),
                                offset: ib_offset,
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
                    submit_us = ts0.elapsed().as_micros();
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
                    // The fence submission already consumed this command buffer.
                    submitted = true;
                }
            }

            if !submitted {
                let ts0 = std::time::Instant::now();
                let _ = cmd.submit();
                submit_us = ts0.elapsed().as_micros();
            }
        }

        self.frame_count = self.frame_count.saturating_add(1);
        if let Some(perf) = &mut self.perf {
            let now = std::time::Instant::now();
            let times = [
                now.duration_since(t0).as_micros(),
                copy_us,
                acquire_us,
                submit_us,
            ];
            for (sum, time) in perf.times_us.iter_mut().zip(times) {
                *sum += time;
            }
            perf.textures += tex_uploads.len();
            perf.texture_bytes += tex_uploads.iter().map(|u| u.data.len()).sum::<usize>();
            perf.geometry_bytes += u64::from(geometry_size);
            perf.buffers += self.geometry.ranges.len();
            perf.draws += draws.len();
            let c = self.frame_count;
            if let Some([ms, p95, max]) = perf.record_interval(c, t0, now) {
                let fps = 1000.0 / ms.max(0.001);
                let [sp, sc, sa, ss] = perf.times_us.map(|us| us as f64 / 30_000.0);
                eprintln!(
                    "PERF f={c} fps={fps:.1} frame_ms={ms:.2} present_ms={sp:.2} (copy={sc:.2} acq={sa:.2} sub={ss:.2}) tex={}({}KB) buf={} draws={} live_tex={} live_buf={} geom_kb={} p95_ms={p95:.2} max_ms={max:.2}",
                    perf.textures,
                    perf.texture_bytes / 1024,
                    perf.buffers,
                    perf.draws,
                    self.textures.len(),
                    self.geometry.ranges.len(),
                    perf.geometry_bytes / 1024,
                );
                *perf = PerfWindow {
                    previous: Some(now),
                    ..PerfWindow::default()
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_times_include_game_work_between_presents_and_expose_slow_frames() {
        let mut perf = PerfWindow::default();
        let start = std::time::Instant::now();
        for frame in 1..=29 {
            let now = start + std::time::Duration::from_millis(10 * frame);
            assert!(perf.record_interval(frame, start, now).is_none());
        }
        let end = start + std::time::Duration::from_millis(350);
        assert_eq!(
            perf.record_interval(30, start, end),
            Some([350.0 / 30.0, 10.0, 60.0])
        );
    }

    #[test]
    fn geometry_keeps_aligned_ranges_and_reuses_space_after_release() {
        let mut data = GeometryStream::default();
        let [a, b, c] = [BufferId(1), BufferId(2), BufferId(3)];
        data.allocate(a, 5);
        data.allocate(b, 17);
        data.write(b, 0, &[9, 8]);
        data.write(a, 3, &[1, 2, 3, 4]);
        data.write(a, 7, &[7]);
        assert_eq!(data.offset(a), Some(0));
        assert_eq!(data.offset(b), Some(16));
        assert_eq!(&data.bytes[..5], &[0, 0, 0, 1, 2]);
        assert!(data.bytes[5..16].iter().all(|&n| n == 0));
        assert_eq!(&data.bytes[16..18], &[9, 8]);
        data.release(a);
        data.allocate(c, 16);
        assert_eq!(data.offset(c), Some(48));
        assert_eq!(data.offset(b), Some(16));
        data.release(c);
        data.release(b);
        assert!(data.bytes.is_empty());
        data.allocate(a, usize::MAX);
        assert_eq!(data.offset(a), None);
        data.allocate(b, 4);
        assert_eq!(data.offset(b), Some(0));
        assert_eq!(&data.bytes, &[0; 4]);
    }

    #[test]
    fn pass_boundaries_preserve_display_color_and_depth_across_offscreen_draws() {
        let mut passes = Vec::new();
        let display = [0.0, 0.0, 640.0, 480.0, 0.0, 1.0];
        let cube = [0.0, 0.0, 128.0, 128.0, 0.0, 1.0];
        let sky = Some(ColorTarget {
            texture: TextureId(7),
            layer: 0,
        });
        pending_pass(&mut passes, None, display, 0, false).draws.end += 1;
        pending_pass(&mut passes, sky, cube, 1, true).color = Some([1.0; 4]);
        pending_pass(&mut passes, sky, cube, 1, true).depth_stencil = Some((0.5, 1));
        pending_pass(&mut passes, sky, cube, 1, false).draws.end += 1;
        pending_pass(&mut passes, sky, cube, 2, false).draws.end += 1;
        pending_pass(&mut passes, None, display, 3, false).draws.end += 1;
        pending_pass(&mut passes, None, display, 4, true).depth_stencil = Some((1.0, 0));
        assert_eq!(passes.len(), 4);
        assert_eq!(passes[0].draws, 0..1);
        assert_eq!(passes[0].color, Some([0.0, 0.0, 0.0, 1.0]));
        assert_eq!(passes[1].target, sky);
        assert_eq!(passes[1].draws, 1..3);
        assert_eq!(passes[1].color, Some([1.0; 4]));
        assert_eq!(passes[1].depth_stencil, Some((0.5, 1)));
        assert_eq!(passes[2].target, None);
        assert_eq!(passes[2].draws, 3..4);
        assert_eq!(passes[2].viewport, display);
        assert_eq!(passes[2].color, None);
        assert_eq!(passes[2].depth_stencil, None);
        assert_eq!(passes[3].color, None);
        assert_eq!(passes[3].depth_stencil, Some((1.0, 0)));
    }

    #[test]
    fn hud_viewport_is_applied_only_on_surfaces_that_can_hold_it() {
        let hud = [0., 16., 640., 448., 0., 1.];
        assert_eq!(attachment_bounds(640, 480, hud), (0., 16., 640., 448.));
        assert_eq!(attachment_bounds(128, 128, hud), (0., 0., 128., 128.));
        assert_eq!(attachment_bounds(160, 120, hud), (0., 0., 160., 120.));
    }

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
