//! Stateful GPU draw encoder, primitive topology converter, and resource/pipeline cache.

use std::collections::{HashMap, HashSet};

use b3_platform::gpu::{
    BlendFactor, BufferId, ColorTarget, CompareOp, CullMode, DrawCall, GpuDevice, PipelineDesc,
    PipelineId, PrimitiveTopology, SamplerDesc, ShaderId, ShaderStage, TextureDesc, TextureFormat,
    TextureId, VertexAttribute, VertexFormat, VertexLayout,
};
use bytemuck::{Pod, Zeroable};

use crate::combiners::{CombinerStage, CombinerState, build_fragment_wgsl};
use crate::texture::{TexDecodeError, XboxTexFormat, decode_xbox_texture_to_rgba8};

/// Xbox NV2A / D3D8 primitive assembly topologies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum XboxPrimitiveType {
    PointList,
    LineList,
    LineLoop,
    LineStrip,
    TriangleList,
    TriangleStrip,
    TriangleFan,
    QuadList,
    QuadStrip,
}

/// Convert an Xbox primitive topology and optional `u16` index stream into a
/// backend-supported [`PrimitiveTopology`] and widened `u32` index buffer.
pub fn convert_topology_to_triangles(
    prim: XboxPrimitiveType,
    indices: Option<&[u16]>,
    vertex_count: u32,
) -> (PrimitiveTopology, Vec<u32>) {
    let src: Vec<u32> = match indices {
        Some(idx) => idx.iter().copied().map(u32::from).collect(),
        None => (0..vertex_count).collect(),
    };

    match prim {
        XboxPrimitiveType::PointList => (PrimitiveTopology::PointList, src),
        XboxPrimitiveType::LineList => (PrimitiveTopology::LineList, src),
        XboxPrimitiveType::LineStrip => (PrimitiveTopology::LineStrip, src),
        XboxPrimitiveType::TriangleList => (PrimitiveTopology::TriangleList, src),
        XboxPrimitiveType::TriangleStrip => (PrimitiveTopology::TriangleStrip, src),
        XboxPrimitiveType::LineLoop => {
            if src.len() < 2 {
                return (PrimitiveTopology::LineList, Vec::new());
            }
            let mut out = Vec::with_capacity(src.len() * 2);
            for i in 0..src.len() {
                out.push(src[i]);
                out.push(src[(i + 1) % src.len()]);
            }
            (PrimitiveTopology::LineList, out)
        }
        XboxPrimitiveType::TriangleFan => {
            if src.len() < 3 {
                return (PrimitiveTopology::TriangleList, Vec::new());
            }
            let tri_count = src.len() - 2;
            let mut out = Vec::with_capacity(tri_count * 3);
            let anchor = src[0];
            for i in 1..(src.len() - 1) {
                out.push(anchor);
                out.push(src[i]);
                out.push(src[i + 1]);
            }
            (PrimitiveTopology::TriangleList, out)
        }
        XboxPrimitiveType::QuadList => {
            let quad_count = src.len() / 4;
            let mut out = Vec::with_capacity(quad_count * 6);
            for q in 0..quad_count {
                let base = q * 4;
                let a = src[base];
                let b = src[base + 1];
                let c = src[base + 2];
                let d = src[base + 3];
                out.extend_from_slice(&[a, b, c, a, c, d]);
            }
            (PrimitiveTopology::TriangleList, out)
        }
        XboxPrimitiveType::QuadStrip => {
            if src.len() < 4 {
                return (PrimitiveTopology::TriangleList, Vec::new());
            }
            let quad_count = (src.len() - 2) / 2;
            let mut out = Vec::with_capacity(quad_count * 6);
            for q in 0..quad_count {
                let base = q * 2;
                let a = src[base];
                let b = src[base + 1];
                let c = src[base + 2];
                let d = src[base + 3];
                out.extend_from_slice(&[a, b, d, a, d, c]);
            }
            (PrimitiveTopology::TriangleList, out)
        }
    }
}

/// Cache key identifying a decoded Xbox texture sourced from guest memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GuestTextureKey {
    pub guest_va: u32,
    pub byte_len: usize,
    pub content_hash: u64,
}

/// Rasterizer, depth, blend, and topology state used to key cached pipelines.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RenderStateKey {
    pub cull: CullMode,
    pub depth_test: bool,
    pub depth_write: bool,
    pub depth_op: CompareOp,
    pub blend_enabled: bool,
    pub src_blend: BlendFactor,
    pub dst_blend: BlendFactor,
    pub topology: PrimitiveTopology,
}

/// Pre-transformed immediate-mode 2D vertex (screen pixel coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Im2dVertex {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub rhw: f32,
    pub color: u32,
    pub u: f32,
    pub v: f32,
}

/// Packed GPU vertex layout emitted for immediate-mode 2D draws.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct GpuIm2dVertex {
    position: [f32; 4],
    color: [f32; 4],
    uv: [f32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PipelineCacheKey {
    vs_shader: ShaderId,
    fs_shader: ShaderId,
    layout_stride: u32,
    layout_attrs: Vec<VertexAttribute>,
    state: RenderStateKey,
}

/// Deterministic 64-bit FNV-1a hash helper.
fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01B3;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    const FNV_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;
    fnv1a_update(FNV_OFFSET, bytes)
}

/// A translated shader and its cache key. Meshes that share a program
/// reuse the source and never hash the entire WGSL string at draw time.
#[derive(Clone)]
pub struct CachedShader {
    source: std::sync::Arc<str>,
    hash: u64,
}

impl From<String> for CachedShader {
    fn from(source: String) -> Self {
        Self {
            hash: fnv1a_64(source.as_bytes()),
            source: source.into(),
        }
    }
}

impl AsRef<str> for CachedShader {
    fn as_ref(&self) -> &str {
        &self.source
    }
}

/// Shader programs, constants and matching texture/sampler pairs for one draw.
pub struct DrawMaterial {
    pub vs_wgsl: CachedShader,
    pub fs_wgsl: CachedShader,
    pub textures: Vec<TextureId>,
    pub samplers: Vec<SamplerDesc>,
    pub uniforms: Vec<u8>,
}

fn hash_texture_content(
    width: u32,
    height: u32,
    fmt: XboxTexFormat,
    src: &[u8],
    palette_bgra: Option<&[[u8; 4]; 256]>,
) -> u64 {
    const FNV_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01B3;
    let mut h = fnv1a_update(FNV_OFFSET, &width.to_le_bytes());
    h = fnv1a_update(h, &height.to_le_bytes());
    h = fnv1a_update(h, &[fmt as u8]);
    h = fnv1a_update(h, &(src.len() as u64).to_le_bytes());

    // Hash 8-byte words directly (much faster than byte-by-byte in unoptimized builds).
    // For large streaming textures (> 64 KiB, e.g. 640x480 XMV frames), sample strided
    // 8-byte words plus head/middle/tail so per-frame hashing stays sub-millisecond.
    if src.len() > SNAPSHOT_LIMIT {
        let step = (src.len() / 256).max(8) & !7;
        let mut off = 0usize;
        while off + 8 <= src.len() {
            let word = u64::from_le_bytes(src[off..off + 8].try_into().unwrap());
            h ^= word;
            h = h.wrapping_mul(FNV_PRIME);
            off += step;
        }
        let tail = src.len() - 8;
        let word = u64::from_le_bytes(src[tail..tail + 8].try_into().unwrap());
        h ^= word;
        h = h.wrapping_mul(FNV_PRIME);
    } else {
        let (chunks, tail) = src.as_chunks::<8>();
        for &chunk in chunks {
            let word = u64::from_le_bytes(chunk);
            h ^= word;
            h = h.wrapping_mul(FNV_PRIME);
        }
        h = fnv1a_update(h, tail);
    }

    if let Some(pal) = palette_bgra {
        for entry in pal {
            h = fnv1a_update(h, entry);
        }
    }
    h
}

fn unpack_argb_to_rgba_f32(argb: u32) -> [f32; 4] {
    let a = ((argb >> 24) & 0xFF) as f32 / 255.0;
    let r = ((argb >> 16) & 0xFF) as f32 / 255.0;
    let g = ((argb >> 8) & 0xFF) as f32 / 255.0;
    let b = (argb & 0xFF) as f32 / 255.0;
    [r, g, b, a]
}

fn im2d_vertex_layout() -> VertexLayout {
    VertexLayout {
        stride: std::mem::size_of::<GpuIm2dVertex>() as u32,
        attributes: vec![
            VertexAttribute {
                location: 0,
                offset: 0,
                format: VertexFormat::Float4,
            },
            VertexAttribute {
                location: 1,
                offset: 16,
                format: VertexFormat::Float4,
            },
            VertexAttribute {
                location: 2,
                offset: 32,
                format: VertexFormat::Float2,
            },
        ],
    }
}

const IM2D_VERTEX_WGSL: &str = r#"
struct Im2dVertexInput {
    @location(0) position: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) uv: vec2<f32>,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) color0: vec4<f32>,
    @location(1) color1: vec4<f32>,
    @location(2) uv0: vec2<f32>,
    @location(3) uv1: vec2<f32>,
    @location(4) uv2: vec2<f32>,
    @location(5) uv3: vec2<f32>,
    @location(6) fog_factor: f32,
};

@vertex
fn vs_main(in: Im2dVertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.position = in.position;
    out.color0 = in.color;
    out.color1 = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    out.uv0 = in.uv;
    out.uv1 = vec2<f32>(0.0, 0.0);
    out.uv2 = vec2<f32>(0.0, 0.0);
    out.uv3 = vec2<f32>(0.0, 0.0);
    out.fog_factor = 1.0;
    return out;
}
"#;

fn im2d_combiner_state(textured: bool) -> CombinerState {
    const fn pack_icw(a: u8, b: u8, c: u8, d: u8) -> u32 {
        ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | (d as u32)
    }
    const fn pack_ocw(cd_dst: u32, ab_dst: u32, sum_dst: u32) -> u32 {
        (cd_dst & 0xF) | ((ab_dst & 0xF) << 4) | ((sum_dst & 0xF) << 8)
    }

    if textured {
        let mut stages: [CombinerStage; 8] = std::array::from_fn(|_| CombinerStage::default());
        // r0 = t0 * v0
        stages[0] = CombinerStage {
            rgb_icw: pack_icw(0x08, 0x04, 0x00, 0x00),
            alpha_icw: pack_icw(0x08, 0x04, 0x00, 0x00),
            rgb_ocw: pack_ocw(0x0, 0xC, 0x0),
            alpha_ocw: pack_ocw(0x0, 0xC, 0x0),
        };
        CombinerState {
            num_stages: 1,
            stages,
            final_cw0: pack_icw(0x00, 0x00, 0x0C, 0x00),
            final_cw1: pack_icw(0x00, 0x00, 0x0C, 0x00),
            bound_textures: 0b0001,
            ..CombinerState::default()
        }
    } else {
        CombinerState {
            num_stages: 0,
            final_cw0: pack_icw(0x00, 0x00, 0x04, 0x00),
            final_cw1: pack_icw(0x00, 0x00, 0x04, 0x00),
            bound_textures: 0,
            ..CombinerState::default()
        }
    }
}

/// Identifies the pixels shared by surface and texture views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GuestSurface {
    pub data: u32,
    pub width: u32,
    pub height: u32,
    pub cube: bool,
}

impl GuestSurface {
    pub fn flat(data: u32, width: u32, height: u32) -> Self {
        Self {
            data,
            width,
            height,
            cube: false,
        }
    }
}

/// Small texture chains are rebound for individual meshes in every camera
/// pass. Comparing their original bytes avoids a serial hash on every bind.
/// Streaming video and larger chains keep only the existing content key.
const SNAPSHOT_LIMIT: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct TextureSlot {
    guest_va: u32,
    width: u32,
    height: u32,
    format: XboxTexFormat,
    byte_len: usize,
}

struct CachedTexture {
    key: GuestTextureKey,
    id: TextureId,
    snapshot: Option<Vec<u8>>,
}

/// Stateful bridge translating Xbox guest textures, topologies, and draws into [`GpuDevice`] commands.
pub struct GpuBridge {
    width: u32,
    height: u32,
    textures: HashMap<TextureSlot, Vec<CachedTexture>>,
    queued_textures: HashSet<TextureId>,
    retired_textures: Vec<TextureId>,
    render_targets: HashMap<GuestSurface, TextureId>,
    active_target: Option<(GuestSurface, u32)>,
    display_surface: Option<GuestSurface>,
    shaders: HashMap<(ShaderStage, u64), ShaderId>,
    pipelines: HashMap<PipelineCacheKey, PipelineId>,
    transient_buffers: Vec<BufferId>,
}

impl GpuBridge {
    /// Create a new [`GpuBridge`] targeting a framebuffer of `width x height` pixels.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            textures: HashMap::new(),
            queued_textures: HashSet::new(),
            retired_textures: Vec::new(),
            render_targets: HashMap::new(),
            active_target: None,
            display_surface: None,
            shaders: HashMap::new(),
            pipelines: HashMap::new(),
            transient_buffers: Vec::new(),
        }
    }

    /// Pixel coordinates in immediate and pretransformed draws are relative
    /// to the current surface, which may be smaller than the display.
    pub fn target_size(&self) -> (u32, u32) {
        self.active_target
            .map_or((self.width, self.height), |(s, _)| (s.width, s.height))
    }

    /// NV097_SET_SURFACE_COLOR_OFFSET can switch between scratch surfaces
    /// without rebinding the device's render target or changing its dimensions.
    pub fn set_color_offset(&mut self, gpu: &mut dyn GpuDevice, data: u32) {
        if let Some((surface, _)) = self.active_target
            && !surface.cube
            && data != 0
        {
            self.set_render_target(gpu, Some((GuestSurface { data, ..surface }, 0)));
        }
    }

    /// Keep a composited guest back buffer sampleable until the frame ends.
    /// The display itself can only be used as a destination.
    pub fn begin_display_surface(&mut self, gpu: &mut dyn GpuDevice, surface: GuestSurface) {
        self.display_surface = Some(surface);
        self.set_render_target(gpu, None);
    }

    /// All six face surfaces of a cube share one sampleable GPU texture.
    pub fn set_render_target(
        &mut self,
        gpu: &mut dyn GpuDevice,
        target: Option<(GuestSurface, u32)>,
    ) {
        let target = target.or_else(|| self.display_surface.map(|surface| (surface, 0)));
        if target == self.active_target {
            return;
        }
        let binding = target.map(|(surface, layer)| {
            let texture = *self.render_targets.entry(surface).or_insert_with(|| {
                gpu.create_texture(TextureDesc {
                    width: surface.width,
                    height: surface.height,
                    format: if surface.cube {
                        TextureFormat::DisplayCube
                    } else {
                        TextureFormat::DisplayColor
                    },
                    mip_levels: 1,
                })
            });
            ColorTarget { texture, layer }
        });
        gpu.set_render_target(binding);
        self.active_target = target;
    }

    /// A prior pass may have written the pixels only on the GPU. Resolve its
    /// color texture before reading guest memory, except for the active target.
    pub fn sample_render_target(&self, surface: GuestSurface) -> Option<TextureId> {
        if self
            .active_target
            .is_some_and(|(active, _)| active == surface)
        {
            return None;
        }
        self.render_targets.get(&surface).copied()
    }

    /// Decode and cache one guest texture level. Dynamic uploads can reuse
    /// a texture in place after the last draw using its old contents has
    /// been presented.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_or_get_guest_texture(
        &mut self,
        gpu: &mut dyn GpuDevice,
        guest_va: u32,
        width: u32,
        height: u32,
        fmt: XboxTexFormat,
        src: &[u8],
        palette_bgra: Option<&[[u8; 4]; 256]>,
    ) -> Result<TextureId, TexDecodeError> {
        self.upload_guest_mips(gpu, guest_va, width, height, fmt, 1, src, palette_bgra)
    }

    /// Decode a complete guest mip chain on a cache miss. The rest of the
    /// chain follows the base level in the same allocation.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_guest_mips(
        &mut self,
        gpu: &mut dyn GpuDevice,
        guest_va: u32,
        width: u32,
        height: u32,
        fmt: XboxTexFormat,
        levels: u32,
        src: &[u8],
        palette_bgra: Option<&[[u8; 4]; 256]>,
    ) -> Result<TextureId, TexDecodeError> {
        if width == 0 || height == 0 || levels == 0 || levels > width.max(height).ilog2() + 1 {
            return Err(TexDecodeError::InvalidDimensions { width, height });
        }
        if let Some(id) = self.sample_render_target(GuestSurface::flat(guest_va, width, height)) {
            return Ok(id);
        }
        let expected = (0..levels)
            .map(|level| fmt.level_size((width >> level).max(1), (height >> level).max(1)))
            .sum::<usize>();
        let src = src.get(..expected).ok_or(TexDecodeError::BufferTooSmall {
            expected,
            actual: src.len(),
        })?;
        let slot = TextureSlot {
            guest_va,
            width,
            height,
            format: fmt,
            byte_len: src.len(),
        };
        let cached = self
            .textures
            .get(&slot)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let palette = palette_bgra.map_or(&[][..], |p| p.as_flattened());
        for entry in cached {
            if let Some(bytes) = &entry.snapshot {
                let (image, colors) = bytes.split_at(src.len());
                if colors == palette && image == src {
                    return Ok(entry.id);
                }
            }
        }
        let content_hash = hash_texture_content(width, height, fmt, src, palette_bgra);
        let key = GuestTextureKey {
            guest_va,
            byte_len: src.len(),
            content_hash,
        };
        if let Some(entry) = cached
            .iter()
            .find(|entry| entry.snapshot.is_none() && entry.key == key)
        {
            return Ok(entry.id);
        }

        // Validate every slice before modifying a cached texture.
        let mut offset = 0;
        let mut decoded = Vec::with_capacity(levels as usize);
        for level in 0..levels {
            let w = (width >> level).max(1);
            let h = (height >> level).max(1);
            let end = offset + fmt.level_size(w, h);
            let data = &src[offset..end];
            decoded.push(decode_xbox_texture_to_rgba8(data, w, h, fmt, palette_bgra)?);
            offset = end;
        }
        // All uploads precede the render passes. A second palette for a car
        // must not recolor earlier draws using the same P8 indices. Recycle
        // slots after present, bounded by the peak simultaneous versions.
        let reuse = cached
            .iter()
            .position(|v| !self.queued_textures.contains(&v.id));
        let id = reuse.map(|i| cached[i].id).unwrap_or_else(|| {
            gpu.create_texture(TextureDesc {
                width,
                height,
                format: TextureFormat::Rgba8Unorm,
                mip_levels: levels,
            })
        });
        let snapshot = (src.len() <= SNAPSHOT_LIMIT).then(|| {
            let mut bytes = Vec::with_capacity(src.len() + palette.len());
            bytes.extend_from_slice(src);
            bytes.extend_from_slice(palette);
            bytes
        });
        for (level, rgba) in decoded.iter().enumerate() {
            gpu.upload_texture_data(id, level as u32, rgba);
        }
        let entry = CachedTexture { key, id, snapshot };
        let versions = self.textures.entry(slot).or_default();
        if let Some(i) = reuse {
            versions[i] = entry;
        } else {
            versions.push(entry);
        }
        Ok(id)
    }

    /// Evict and destroy any cached textures overlapping the guest virtual address range `[start_va, start_va + len)`.
    pub fn invalidate_guest_range(&mut self, gpu: &mut dyn GpuDevice, start_va: u32, len: usize) {
        if len == 0 {
            return;
        }
        let range_start = u64::from(start_va);
        let range_end = range_start.saturating_add(len as u64);

        let mut evicted = Vec::new();
        self.textures.retain(|slot, versions| {
            let start = u64::from(slot.guest_va);
            let end = start.saturating_add(slot.byte_len as u64);
            if start < range_end && range_start < end {
                evicted.extend(versions.iter().map(|v| v.id));
                return false;
            }
            true
        });

        self.render_targets.retain(|&key, &mut id| {
            let start = u64::from(key.data);
            let layers = if key.cube { 6 } else { 1 };
            let end = start + u64::from(key.width) * u64::from(key.height) * 4 * layers;
            if start < range_end
                && range_start < end
                && self.active_target.is_none_or(|(active, _)| active != key)
            {
                evicted.push(id);
                return false;
            }
            true
        });

        for tex_id in evicted {
            if self.queued_textures.contains(&tex_id) {
                self.retired_textures.push(tex_id);
            } else {
                gpu.destroy_texture(tex_id);
            }
        }
    }

    /// Number of currently cached guest textures.
    pub fn cached_texture_count(&self) -> usize {
        self.textures.values().map(Vec::len).sum()
    }

    /// Number of currently cached graphics pipelines.
    pub fn cached_pipeline_count(&self) -> usize {
        self.pipelines.len()
    }

    /// Clear color and optionally depth/stencil targets.
    pub fn clear(
        &mut self,
        gpu: &mut dyn GpuDevice,
        color: [f32; 4],
        depth: Option<f32>,
        stencil: Option<u8>,
    ) {
        gpu.clear_color(color);
        if depth.is_some() || stencil.is_some() {
            gpu.clear_depth_stencil(depth.unwrap_or(1.0), stencil.unwrap_or(0));
        }
    }

    /// Present the completed frame and release transient per-frame vertex/index buffers.
    pub fn present(&mut self, gpu: &mut dyn GpuDevice) {
        self.present_with_viewport(gpu, [0., 0., self.width as f32, self.height as f32, 0., 1.]);
    }

    /// A guest viewport can be inset for the HUD. Copy the complete display
    /// image at the native aspect ratio and keep the guest viewport intact.
    pub fn present_with_viewport(&mut self, gpu: &mut dyn GpuDevice, viewport: [f32; 6]) {
        if let Some(surface) = self.display_surface.take() {
            self.set_render_target(gpu, None);
            if let Some(texture) = self.sample_render_target(surface) {
                let vertices = [[0., 0.], [1., 0.], [1., 1.], [0., 1.]].map(|[u, v]| Im2dVertex {
                    x: u * self.width as f32,
                    y: v * self.height as f32,
                    z: 0.,
                    rhw: 1.,
                    color: u32::MAX,
                    u,
                    v,
                });
                let state = RenderStateKey {
                    cull: CullMode::None,
                    depth_test: false,
                    depth_write: false,
                    depth_op: CompareOp::Always,
                    blend_enabled: false,
                    src_blend: BlendFactor::One,
                    dst_blend: BlendFactor::Zero,
                    topology: PrimitiveTopology::TriangleList,
                };
                gpu.set_viewport(0., 0., self.width as f32, self.height as f32, 0., 1.);
                self.submit_im2d(
                    gpu,
                    XboxPrimitiveType::QuadList,
                    &vertices,
                    None,
                    Some(texture),
                    &state,
                );
                let [x, y, w, h, min, max] = viewport;
                gpu.set_viewport(x, y, w, h, min, max);
            }
        }
        gpu.present();
        self.queued_textures.clear();
        for id in self.retired_textures.drain(..) {
            gpu.destroy_texture(id);
        }
        for id in self.transient_buffers.drain(..) {
            gpu.destroy_buffer(id);
        }
    }

    fn get_or_create_shader(
        &mut self,
        gpu: &mut dyn GpuDevice,
        stage: ShaderStage,
        wgsl: &str,
        hash: u64,
    ) -> ShaderId {
        let key = (stage, hash);
        if let Some(&id) = self.shaders.get(&key) {
            return id;
        }
        let id = gpu.create_shader_wgsl(stage, wgsl);
        self.shaders.insert(key, id);
        id
    }

    fn get_or_create_pipeline(
        &mut self,
        gpu: &mut dyn GpuDevice,
        vs_shader: ShaderId,
        fs_shader: ShaderId,
        layout: VertexLayout,
        state: &RenderStateKey,
    ) -> PipelineId {
        let key = PipelineCacheKey {
            vs_shader,
            fs_shader,
            layout_stride: layout.stride,
            layout_attrs: layout.attributes.clone(),
            state: state.clone(),
        };
        if let Some(&id) = self.pipelines.get(&key) {
            return id;
        }
        let desc = PipelineDesc {
            vertex_shader: vs_shader,
            fragment_shader: fs_shader,
            layout,
            topology: state.topology,
            cull: state.cull,
            depth_test: state.depth_test,
            depth_write: state.depth_write,
            depth_op: state.depth_op,
            blend_enabled: state.blend_enabled,
            src_blend: state.src_blend,
            dst_blend: state.dst_blend,
        };
        let id = gpu.create_pipeline(desc);
        self.pipelines.insert(key, id);
        id
    }

    /// Encode and submit an immediate-mode 2D draw, converting screen-space coordinates to NDC
    /// and expanding Xbox primitive topologies.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_im2d(
        &mut self,
        gpu: &mut dyn GpuDevice,
        prim: XboxPrimitiveType,
        verts: &[Im2dVertex],
        indices: Option<&[u16]>,
        texture: Option<TextureId>,
        state: &RenderStateKey,
    ) {
        if verts.is_empty() {
            return;
        }
        let (out_topology, expanded_indices) =
            convert_topology_to_triangles(prim, indices, verts.len() as u32);
        if expanded_indices.is_empty() {
            return;
        }

        let (width, height) = self.target_size();
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        let gpu_verts: Vec<GpuIm2dVertex> = verts
            .iter()
            .map(|v| {
                let ndc_x = (v.x / w) * 2.0 - 1.0;
                let ndc_y = 1.0 - (v.y / h) * 2.0;
                GpuIm2dVertex {
                    position: [ndc_x, ndc_y, v.z, 1.0],
                    color: unpack_argb_to_rgba_f32(v.color),
                    uv: [v.u, v.v],
                }
            })
            .collect();

        let vs = self.get_or_create_shader(
            gpu,
            ShaderStage::Vertex,
            IM2D_VERTEX_WGSL,
            fnv1a_64(IM2D_VERTEX_WGSL.as_bytes()),
        );
        let fs_wgsl = build_fragment_wgsl(&im2d_combiner_state(texture.is_some()));
        let fs = self.get_or_create_shader(
            gpu,
            ShaderStage::Fragment,
            &fs_wgsl,
            fnv1a_64(fs_wgsl.as_bytes()),
        );

        let mut effective_state = state.clone();
        effective_state.topology = out_topology;
        let pipeline =
            self.get_or_create_pipeline(gpu, vs, fs, im2d_vertex_layout(), &effective_state);

        let vb_bytes = bytemuck::cast_slice(&gpu_verts);
        let vb = gpu.create_buffer(vb_bytes.len());
        gpu.upload_buffer_data(vb, 0, vb_bytes);
        self.transient_buffers.push(vb);

        let ib_bytes = bytemuck::cast_slice(&expanded_indices);
        let ib = gpu.create_buffer(ib_bytes.len());
        gpu.upload_buffer_data(ib, 0, ib_bytes);
        self.transient_buffers.push(ib);

        let call = DrawCall {
            pipeline,
            vertex_buffer: vb,
            index_buffer: Some(ib),
            textures: texture.into_iter().collect(),
            samplers: Vec::new(),
            uniform_bytes: Vec::new(),
            vertex_count: verts.len() as u32,
            index_count: expanded_indices.len() as u32,
            first_vertex: 0,
            first_index: 0,
        };
        self.queued_textures.extend(call.textures.iter().copied());
        gpu.draw(&call);
    }

    /// Encode and submit a 3D batch draw with shader and pipeline caching keyed by content hash,
    /// vertex layout, and render state.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_3d_batch(
        &mut self,
        gpu: &mut dyn GpuDevice,
        prim: XboxPrimitiveType,
        vertex_bytes: &[u8],
        layout: VertexLayout,
        indices: Option<&[u16]>,
        vertex_count: u32,
        textures: &[TextureId],
        uniforms: &[u8],
        vs_wgsl: &str,
        fs_wgsl: &str,
        state: &RenderStateKey,
    ) {
        let material = DrawMaterial {
            vs_wgsl: vs_wgsl.to_owned().into(),
            fs_wgsl: fs_wgsl.to_owned().into(),
            textures: textures.to_vec(),
            samplers: Vec::new(),
            uniforms: uniforms.to_vec(),
        };
        self.submit_material(
            gpu,
            prim,
            vertex_bytes,
            layout,
            indices,
            vertex_count,
            material,
            state,
        );
    }

    /// Submit a mesh with the translated programs and stage bindings captured at draw time.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_material(
        &mut self,
        gpu: &mut dyn GpuDevice,
        prim: XboxPrimitiveType,
        vertex_bytes: &[u8],
        layout: VertexLayout,
        indices: Option<&[u16]>,
        vertex_count: u32,
        material: DrawMaterial,
        state: &RenderStateKey,
    ) {
        if vertex_bytes.is_empty() || vertex_count == 0 {
            return;
        }
        let (out_topology, expanded_indices) =
            convert_topology_to_triangles(prim, indices, vertex_count);
        if expanded_indices.is_empty() {
            return;
        }

        let vs = self.get_or_create_shader(
            gpu,
            ShaderStage::Vertex,
            material.vs_wgsl.as_ref(),
            material.vs_wgsl.hash,
        );
        let fs = self.get_or_create_shader(
            gpu,
            ShaderStage::Fragment,
            material.fs_wgsl.as_ref(),
            material.fs_wgsl.hash,
        );

        let mut effective_state = state.clone();
        effective_state.topology = out_topology;
        let pipeline = self.get_or_create_pipeline(gpu, vs, fs, layout, &effective_state);

        let vb = gpu.create_buffer(vertex_bytes.len());
        gpu.upload_buffer_data(vb, 0, vertex_bytes);
        self.transient_buffers.push(vb);

        let ib_bytes = bytemuck::cast_slice(&expanded_indices);
        let ib = gpu.create_buffer(ib_bytes.len());
        gpu.upload_buffer_data(ib, 0, ib_bytes);
        self.transient_buffers.push(ib);

        let call = DrawCall {
            pipeline,
            vertex_buffer: vb,
            index_buffer: Some(ib),
            textures: material.textures,
            samplers: material.samplers,
            uniform_bytes: material.uniforms,
            vertex_count,
            index_count: expanded_indices.len() as u32,
            first_vertex: 0,
            first_index: 0,
        };
        self.queued_textures.extend(call.textures.iter().copied());
        gpu.draw(&call);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_platform::gpu::{BufferId, ShaderFormatCap};

    #[derive(Default)]
    struct RecordingGpu {
        next_id: u64,
        created_textures: u32,
        levels: Vec<u32>,
        uploads: Vec<(TextureId, u32, usize, [u8; 4])>,
        target: Option<ColorTarget>,
        destroyed_textures: Vec<TextureId>,
        created_shaders: u32,
        created_pipelines: u32,
        buffers: HashMap<BufferId, Vec<u8>>,
        draws: Vec<DrawCall>,
        clears: Vec<[f32; 4]>,
        depth_clears: Vec<(f32, u8)>,
        presents: u32,
    }

    impl RecordingGpu {
        fn alloc_id(&mut self) -> u64 {
            self.next_id += 1;
            self.next_id
        }
    }

    impl GpuDevice for RecordingGpu {
        fn shader_format_cap(&self) -> ShaderFormatCap {
            ShaderFormatCap::SpirV
        }
        fn create_texture(&mut self, desc: TextureDesc) -> TextureId {
            self.levels.push(desc.mip_levels);
            self.created_textures += 1;
            TextureId(self.alloc_id())
        }
        fn upload_texture_data(&mut self, id: TextureId, mip_level: u32, data: &[u8]) {
            self.uploads
                .push((id, mip_level, data.len(), data[..4].try_into().unwrap()));
        }
        fn destroy_texture(&mut self, id: TextureId) {
            self.destroyed_textures.push(id);
        }
        fn create_buffer(&mut self, size: usize) -> BufferId {
            let id = BufferId(self.alloc_id());
            self.buffers.insert(id, vec![0u8; size]);
            id
        }
        fn upload_buffer_data(&mut self, id: BufferId, offset: usize, data: &[u8]) {
            if let Some(buf) = self.buffers.get_mut(&id) {
                buf[offset..offset + data.len()].copy_from_slice(data);
            }
        }
        fn destroy_buffer(&mut self, id: BufferId) {
            self.buffers.remove(&id);
        }
        fn create_shader_wgsl(&mut self, _stage: ShaderStage, _wgsl_source: &str) -> ShaderId {
            self.created_shaders += 1;
            ShaderId(self.alloc_id())
        }
        fn create_pipeline(&mut self, _desc: PipelineDesc) -> PipelineId {
            self.created_pipelines += 1;
            PipelineId(self.alloc_id())
        }
        fn set_render_target(&mut self, target: Option<ColorTarget>) {
            self.target = target;
        }
        fn clear_color(&mut self, rgba: [f32; 4]) {
            self.clears.push(rgba);
        }
        fn clear_depth_stencil(&mut self, depth: f32, stencil: u8) {
            self.depth_clears.push((depth, stencil));
        }
        fn set_viewport(
            &mut self,
            _x: f32,
            _y: f32,
            _width: f32,
            _height: f32,
            _min_depth: f32,
            _max_depth: f32,
        ) {
        }
        fn set_scissor(&mut self, _x: i32, _y: i32, _width: u32, _height: u32) {}
        fn draw(&mut self, call: &DrawCall) {
            self.draws.push(call.clone());
        }
        fn present(&mut self) {
            self.presents += 1;
        }
    }

    fn default_state() -> RenderStateKey {
        RenderStateKey {
            cull: CullMode::None,
            depth_test: true,
            depth_write: true,
            depth_op: CompareOp::LessEqual,
            blend_enabled: false,
            src_blend: BlendFactor::One,
            dst_blend: BlendFactor::Zero,
            topology: PrimitiveTopology::TriangleList,
        }
    }

    #[test]
    fn display_sampling_keeps_the_previous_pass_and_presents_once() {
        let mut bridge = GpuBridge::new(640, 480);
        let mut gpu = RecordingGpu::default();
        let display = GuestSurface::flat(0x1000, 640, 480);
        let scratch = GuestSurface::flat(0x20_0000, 320, 240);
        bridge.begin_display_surface(&mut gpu, display);
        let texture = gpu.target.unwrap().texture;
        assert_eq!(bridge.sample_render_target(display), None);
        bridge.set_render_target(&mut gpu, Some((scratch, 0)));
        assert_eq!(bridge.target_size(), (320, 240));
        assert_eq!(bridge.sample_render_target(display), Some(texture));
        bridge.set_render_target(&mut gpu, None);
        assert_eq!(gpu.target.unwrap().texture, texture);
        bridge.present(&mut gpu);
        assert!(gpu.target.is_none());
        assert_eq!(gpu.draws[0].textures, [texture]);
        assert_eq!(gpu.draws[0].index_count, 6);
        bridge.present(&mut gpu);
        assert_eq!(gpu.draws.len(), 1);
    }

    #[test]
    fn expands_quads_and_fans_and_submits_cached_pipeline_draws_to_headless() {
        let (quad_topo, quad_idx) =
            convert_topology_to_triangles(XboxPrimitiveType::QuadList, None, 8);
        assert_eq!(quad_topo, PrimitiveTopology::TriangleList);
        assert_eq!(quad_idx, vec![0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7]);

        let (fan_topo, fan_idx) =
            convert_topology_to_triangles(XboxPrimitiveType::TriangleFan, None, 5);
        assert_eq!(fan_topo, PrimitiveTopology::TriangleList);
        assert_eq!(fan_idx, vec![0, 1, 2, 0, 2, 3, 0, 3, 4]);

        let (qs_topo, qs_idx) =
            convert_topology_to_triangles(XboxPrimitiveType::QuadStrip, None, 6);
        assert_eq!(qs_topo, PrimitiveTopology::TriangleList);
        assert_eq!(qs_idx, vec![0, 1, 3, 0, 3, 2, 2, 3, 5, 2, 5, 4]);

        let (ll_topo, ll_idx) =
            convert_topology_to_triangles(XboxPrimitiveType::LineLoop, Some(&[10, 20, 30]), 0);
        assert_eq!(ll_topo, PrimitiveTopology::LineList);
        assert_eq!(ll_idx, vec![10, 20, 20, 30, 30, 10]);

        let (ts_topo, ts_idx) =
            convert_topology_to_triangles(XboxPrimitiveType::TriangleStrip, Some(&[0, 1, 2, 3]), 0);
        assert_eq!(ts_topo, PrimitiveTopology::TriangleStrip);
        assert_eq!(ts_idx, vec![0, 1, 2, 3]);

        // Test texture caching & range invalidation.
        let mut gpu = RecordingGpu::default();
        let mut bridge = GpuBridge::new(640, 480);
        let tex_bytes = [0xFFu8; 4 * 4 * 4]; // 4x4 A8R8G8B8
        let t1 = bridge
            .upload_or_get_guest_texture(
                &mut gpu,
                0x8000_1000,
                4,
                4,
                XboxTexFormat::LinearA8R8G8B8,
                &tex_bytes,
                None,
            )
            .expect("upload 1");
        let t2 = bridge
            .upload_or_get_guest_texture(
                &mut gpu,
                0x8000_1000,
                4,
                4,
                XboxTexFormat::LinearA8R8G8B8,
                &tex_bytes,
                None,
            )
            .expect("upload 2 cached");
        assert_eq!(t1, t2);
        assert_eq!(gpu.created_textures, 1);
        assert_eq!(bridge.cached_texture_count(), 1);

        bridge.invalidate_guest_range(&mut gpu, 0x8000_1010, 16);
        assert_eq!(bridge.cached_texture_count(), 0);
        assert_eq!(gpu.destroyed_textures, vec![t1]);

        // Test submit_im2d NDC conversion, topology expansion, and draw recording.
        let state = default_state();
        let verts = [
            Im2dVertex {
                x: 0.0,
                y: 0.0,
                z: 0.5,
                rhw: 1.0,
                color: 0xFFFF_0000,
                u: 0.0,
                v: 0.0,
            },
            Im2dVertex {
                x: 640.0,
                y: 0.0,
                z: 0.5,
                rhw: 1.0,
                color: 0xFF00_FF00,
                u: 1.0,
                v: 0.0,
            },
            Im2dVertex {
                x: 640.0,
                y: 480.0,
                z: 0.5,
                rhw: 1.0,
                color: 0xFF00_00FF,
                u: 1.0,
                v: 1.0,
            },
            Im2dVertex {
                x: 0.0,
                y: 480.0,
                z: 0.5,
                rhw: 1.0,
                color: 0xFFFF_FFFF,
                u: 0.0,
                v: 1.0,
            },
        ];
        bridge.submit_im2d(&mut gpu, XboxPrimitiveType::QuadList, &verts, None, Some(t1), &state);
        assert_eq!(gpu.draws.len(), 1);
        assert_eq!(gpu.draws[0].index_count, 6);
        assert_eq!(gpu.draws[0].vertex_count, 4);
        assert_eq!(gpu.draws[0].textures, vec![t1]);
        assert_eq!(bridge.cached_pipeline_count(), 1);

        let uploaded_vb = &gpu.buffers[&gpu.draws[0].vertex_buffer];
        let v0: &GpuIm2dVertex = bytemuck::from_bytes(&uploaded_vb[..40]);
        assert!((v0.position[0] - (-1.0)).abs() < 1e-5);
        assert!((v0.position[1] - 1.0).abs() < 1e-5);
        let v2: &GpuIm2dVertex = bytemuck::from_bytes(&uploaded_vb[80..120]);
        assert!((v2.position[0] - 1.0).abs() < 1e-5);
        assert!((v2.position[1] - (-1.0)).abs() < 1e-5);

        // Repeat submit_im2d reuses cached shaders & pipeline.
        bridge.submit_im2d(&mut gpu, XboxPrimitiveType::QuadList, &verts, None, Some(t1), &state);
        assert_eq!(gpu.draws.len(), 2);
        assert_eq!(bridge.cached_pipeline_count(), 1);
        assert_eq!(gpu.created_pipelines, 1);

        // Test submit_3d_batch caches shaders & pipelines across repeated calls.
        let layout = VertexLayout {
            stride: 12,
            attributes: vec![VertexAttribute {
                location: 0,
                offset: 0,
                format: VertexFormat::Float3,
            }],
        };
        let vbytes = [0u8; 36];
        let vs = "@vertex fn vs_main(@location(0) p: vec3<f32>) -> @builtin(position) vec4<f32> { return vec4<f32>(p, 1.0); }";
        let fs = "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }";

        bridge.submit_3d_batch(
            &mut gpu,
            XboxPrimitiveType::TriangleList,
            &vbytes,
            layout.clone(),
            None,
            3,
            &[t1],
            &[1, 2, 3, 4],
            vs,
            fs,
            &state,
        );
        bridge.submit_3d_batch(
            &mut gpu,
            XboxPrimitiveType::TriangleList,
            &vbytes,
            layout,
            None,
            3,
            &[t1],
            &[5, 6, 7, 8],
            vs,
            fs,
            &state,
        );
        assert_eq!(gpu.draws.len(), 4);
        assert_eq!(bridge.cached_pipeline_count(), 2);
        assert_eq!(gpu.created_pipelines, 2);
        assert_eq!(gpu.draws[2].uniform_bytes, vec![1, 2, 3, 4]);
        assert_eq!(gpu.draws[3].uniform_bytes, vec![5, 6, 7, 8]);

        bridge.clear(&mut gpu, [0.1, 0.2, 0.3, 1.0], Some(1.0), Some(0));
        assert_eq!(gpu.clears.len(), 1);
        assert_eq!(gpu.depth_clears, vec![(1.0, 0)]);
        bridge.present(&mut gpu);
        assert_eq!(gpu.presents, 1);
    }

    #[test]
    fn im2d_vertex_wgsl_is_valid_naga() {
        let module = naga::front::wgsl::parse_str(IM2D_VERTEX_WGSL).expect("parse IM2D_VERTEX_WGSL");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .expect("validate IM2D_VERTEX_WGSL");

        let fs_tex = build_fragment_wgsl(&im2d_combiner_state(true));
        let fs_mod = naga::front::wgsl::parse_str(&fs_tex).expect("parse textured fs");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&fs_mod)
        .expect("validate textured fs");

        let fs_col = build_fragment_wgsl(&im2d_combiner_state(false));
        let fs_col_mod = naga::front::wgsl::parse_str(&fs_col).expect("parse untextured fs");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&fs_col_mod)
        .expect("validate untextured fs");
    }

    #[test]
    fn texture_views_sample_the_rendered_surface_after_switching_back() {
        let mut gpu = RecordingGpu::default();
        let mut bridge = GpuBridge::new(640, 480);
        let sky = GuestSurface::flat(0x0300_0000, 64, 32);
        bridge.set_render_target(&mut gpu, Some((sky, 0)));
        let sky_id = gpu.target.unwrap().texture;
        assert_eq!(bridge.sample_render_target(sky), None);
        let vertex = Im2dVertex {
            x: 64.0,
            y: 32.0,
            z: 0.0,
            rhw: 1.0,
            color: u32::MAX,
            u: 1.0,
            v: 1.0,
        };
        bridge.submit_im2d(
            &mut gpu,
            XboxPrimitiveType::QuadList,
            &[vertex; 4],
            None,
            None,
            &default_state(),
        );
        let vb = &gpu.buffers[&gpu.draws[0].vertex_buffer];
        let v: &GpuIm2dVertex = bytemuck::from_bytes(&vb[..40]);
        assert_eq!(v.position, [1.0, -1.0, 0.0, 1.0]);

        bridge.set_render_target(&mut gpu, None);
        assert_eq!(bridge.sample_render_target(sky), Some(sky_id));
        assert_eq!(
            bridge.sample_render_target(GuestSurface {
                height: sky.height * 2,
                ..sky
            }),
            None
        );
        let sample = |bridge: &mut GpuBridge, gpu: &mut RecordingGpu| {
            bridge
                .upload_or_get_guest_texture(
                    gpu,
                    sky.data,
                    sky.width,
                    sky.height,
                    XboxTexFormat::A8R8G8B8,
                    &[0; 64 * 32 * 4],
                    None,
                )
                .unwrap()
        };
        assert_eq!(sample(&mut bridge, &mut gpu), sky_id);
        assert_eq!(gpu.created_textures, 1);
        bridge.invalidate_guest_range(&mut gpu, sky.data + 4, 4);
        assert_eq!(gpu.destroyed_textures, [sky_id]);
        assert_ne!(sample(&mut bridge, &mut gpu), sky_id);
    }

    #[test]
    fn uploads_and_caches_each_compressed_level_down_to_one_texel() {
        let mut gpu = RecordingGpu::default();
        let mut bridge = GpuBridge::new(640, 480);
        let mut data = Vec::new();
        for color in [0xf800u16, 0x07e0, 0x001f] {
            data.extend_from_slice(&color.to_le_bytes());
            data.extend_from_slice(&[0; 6]);
        }
        let upload = |bridge: &mut GpuBridge, gpu: &mut RecordingGpu, levels, src: &[u8]| {
            bridge.upload_guest_mips(
                gpu,
                0x0100_0000,
                4,
                4,
                XboxTexFormat::Dxt1,
                levels,
                src,
                None,
            )
        };
        assert!(upload(&mut bridge, &mut gpu, 3, &data[..23]).is_err());
        assert_eq!(gpu.created_textures, 0);
        let id = upload(&mut bridge, &mut gpu, 3, &data).unwrap();
        assert_eq!(gpu.levels, [3]);
        assert_eq!(
            gpu.uploads,
            [
                (id, 0, 64, [255, 0, 0, 255]),
                (id, 1, 16, [0, 255, 0, 255]),
                (id, 2, 4, [0, 0, 255, 255]),
            ]
        );
        assert_eq!(upload(&mut bridge, &mut gpu, 3, &data).unwrap(), id);
        assert_eq!(gpu.uploads.len(), 3);
        assert_ne!(upload(&mut bridge, &mut gpu, 1, &data).unwrap(), id);
        assert_eq!(gpu.levels, [3, 1]);
        bridge.invalidate_guest_range(&mut gpu, 0x0100_0010, 8);
        assert_eq!(gpu.destroyed_textures, [id]);
        assert_eq!(bridge.cached_texture_count(), 1);
    }

    #[test]
    fn repeated_binds_check_palette_and_guest_pixels_before_reusing_an_upload() {
        let mut gpu = RecordingGpu::default();
        let mut bridge = GpuBridge::new(640, 480);
        let mut palette = [[0u8; 4]; 256];
        palette[0] = [0, 0, 255, 255];
        let mut bind = |gpu: &mut RecordingGpu, pixels: &[u8], palette: &[[u8; 4]; 256]| {
            bridge
                .upload_or_get_guest_texture(
                    gpu,
                    0x0100_0000,
                    2,
                    2,
                    XboxTexFormat::P8,
                    pixels,
                    Some(palette),
                )
                .unwrap()
        };
        let id = bind(&mut gpu, &[0; 4], &palette);
        assert_eq!(bind(&mut gpu, &[0; 4], &palette), id);
        palette[0] = [255, 0, 0, 255];
        assert_eq!(bind(&mut gpu, &[0; 4], &palette), id);
        assert_eq!(bind(&mut gpu, &[1; 4], &palette), id);
        assert_eq!(
            gpu.uploads,
            [
                (id, 0, 16, [255, 0, 0, 255]),
                (id, 0, 16, [0, 0, 255, 255]),
                (id, 0, 16, [0, 0, 0, 0])
            ]
        );
    }

    #[test]
    fn two_draws_can_share_p8_pixels_with_different_palettes_before_present() {
        let mut gpu = RecordingGpu::default();
        let mut bridge = GpuBridge::new(640, 480);
        let address = 0x0200_0000;
        let draw = |bridge: &mut GpuBridge, gpu: &mut RecordingGpu, color| {
            let palette = [color; 256];
            let id = bridge
                .upload_or_get_guest_texture(
                    gpu,
                    address,
                    2,
                    2,
                    XboxTexFormat::P8,
                    &[0; 4],
                    Some(&palette),
                )
                .unwrap();
            let v = Im2dVertex {
                x: 0.,
                y: 0.,
                z: 0.,
                rhw: 1.,
                color: u32::MAX,
                u: 0.,
                v: 0.,
            };
            bridge.submit_im2d(
                gpu,
                XboxPrimitiveType::TriangleList,
                &[v; 3],
                None,
                Some(id),
                &default_state(),
            );
            id
        };
        let red = draw(&mut bridge, &mut gpu, [0, 0, 255, 255]);
        let blue = draw(&mut bridge, &mut gpu, [255, 0, 0, 255]);
        assert_ne!(red, blue);
        assert_eq!(draw(&mut bridge, &mut gpu, [0, 0, 255, 255]), red);
        assert_eq!(gpu.uploads.len(), 2);
        bridge.present(&mut gpu);
        assert_eq!(draw(&mut bridge, &mut gpu, [255, 0, 0, 255]), blue);
        assert_eq!(draw(&mut bridge, &mut gpu, [0, 255, 0, 255]), red);
        assert_eq!(gpu.created_textures, 2);
        bridge.invalidate_guest_range(&mut gpu, address, 4);
        assert_eq!(bridge.cached_texture_count(), 0);
        assert!(gpu.destroyed_textures.is_empty());
        bridge.present(&mut gpu);
        assert_eq!(gpu.destroyed_textures, [red, blue]);
    }

    #[test]
    fn dynamic_texture_slot_reuses_gpu_texture_in_place() {
        let mut bridge = GpuBridge::new(640, 480);
        let mut gpu = RecordingGpu::default();
        let frame1 = vec![0x11u8; 4 * 4 * 4];
        let frame2 = vec![0x22u8; 4 * 4 * 4];

        let id1 = bridge
            .upload_or_get_guest_texture(
                &mut gpu,
                0x021B_1400,
                4,
                4,
                XboxTexFormat::LinearA8R8G8B8,
                &frame1,
                None,
            )
            .unwrap();
        let id2 = bridge
            .upload_or_get_guest_texture(
                &mut gpu,
                0x021B_1400,
                4,
                4,
                XboxTexFormat::LinearA8R8G8B8,
                &frame2,
                None,
            )
            .unwrap();

        assert_eq!(id1, id2, "same dynamic slot must reuse existing TextureId");
        assert_eq!(gpu.created_textures, 1, "must not leak new GPU textures");
        assert_eq!(bridge.cached_texture_count(), 1);

        bridge.invalidate_guest_range(&mut gpu, 0x021B_1400, frame2.len());
        assert_eq!(bridge.cached_texture_count(), 0);
        let id3 = bridge
            .upload_or_get_guest_texture(
                &mut gpu,
                0x021B_1400,
                4,
                4,
                XboxTexFormat::LinearA8R8G8B8,
                &frame2,
                None,
            )
            .unwrap();
        assert_ne!(id3, id1, "after invalidation a new TextureId should be allocated");
        assert_eq!(gpu.created_textures, 2);
    }
}
