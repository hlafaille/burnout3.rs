//! Stateful GPU draw encoder, primitive topology converter, and resource/pipeline cache.

use std::collections::HashMap;

use b3_platform::gpu::{
    BlendFactor, BufferId, CompareOp, CullMode, DrawCall, GpuDevice, PipelineDesc, PipelineId,
    PrimitiveTopology, ShaderId, ShaderStage, TextureDesc, TextureFormat, TextureId,
    VertexAttribute, VertexFormat, VertexLayout,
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
    if src.len() > 65_536 {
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
        let mut chunks = src.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_le_bytes(chunk.try_into().unwrap());
            h ^= word;
            h = h.wrapping_mul(FNV_PRIME);
        }
        h = fnv1a_update(h, chunks.remainder());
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

/// Stateful bridge translating Xbox guest textures, topologies, and draws into [`GpuDevice`] commands.
pub struct GpuBridge {
    width: u32,
    height: u32,
    textures: HashMap<GuestTextureKey, TextureId>,
    slot_textures: HashMap<(u32, u32, u32, XboxTexFormat, usize), (GuestTextureKey, TextureId)>,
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
            slot_textures: HashMap::new(),
            shaders: HashMap::new(),
            pipelines: HashMap::new(),
            transient_buffers: Vec::new(),
        }
    }

    /// Decode and upload an Xbox guest texture if not already cached under its guest range and content hash.
    /// Reuses the existing GPU texture in-place when dynamic content (e.g. XMV video frames) updates at
    /// the same `(guest_va, width, height, fmt, byte_len)` slot instead of leaking new GPU textures.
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
        let content_hash = hash_texture_content(width, height, fmt, src, palette_bgra);
        let key = GuestTextureKey {
            guest_va,
            byte_len: src.len(),
            content_hash,
        };
        if let Some(&id) = self.textures.get(&key) {
            return Ok(id);
        }

        let rgba = decode_xbox_texture_to_rgba8(src, width, height, fmt, palette_bgra)?;
        let slot_key = (guest_va, width, height, fmt, src.len());
        if let Some((old_key, existing_id)) = self.slot_textures.get_mut(&slot_key) {
            let id = *existing_id;
            self.textures.remove(old_key);
            *old_key = key.clone();
            gpu.upload_texture_data(id, 0, &rgba);
            self.textures.insert(key, id);
            return Ok(id);
        }

        let id = gpu.create_texture(TextureDesc {
            width,
            height,
            format: TextureFormat::Rgba8Unorm,
            mip_levels: 1,
        });
        gpu.upload_texture_data(id, 0, &rgba);
        self.slot_textures.insert(slot_key, (key.clone(), id));
        self.textures.insert(key, id);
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
        self.textures.retain(|key, &mut tex_id| {
            let tex_start = u64::from(key.guest_va);
            let tex_end = tex_start.saturating_add(key.byte_len as u64);
            let overlaps = tex_start < range_end && range_start < tex_end;
            if overlaps {
                evicted.push(tex_id);
                false
            } else {
                true
            }
        });
        self.slot_textures.retain(|&(va, _, _, _, blen), _| {
            let tex_start = u64::from(va);
            let tex_end = tex_start.saturating_add(blen as u64);
            !(tex_start < range_end && range_start < tex_end)
        });

        for tex_id in evicted {
            gpu.destroy_texture(tex_id);
        }
    }

    /// Number of currently cached guest textures.
    pub fn cached_texture_count(&self) -> usize {
        self.textures.len()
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
        gpu.present();
        for id in self.transient_buffers.drain(..) {
            gpu.destroy_buffer(id);
        }
    }

    fn get_or_create_shader(
        &mut self,
        gpu: &mut dyn GpuDevice,
        stage: ShaderStage,
        wgsl: &str,
    ) -> ShaderId {
        let key = (stage, fnv1a_64(wgsl.as_bytes()));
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

        let w = self.width.max(1) as f32;
        let h = self.height.max(1) as f32;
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

        let vs = self.get_or_create_shader(gpu, ShaderStage::Vertex, IM2D_VERTEX_WGSL);
        let fs_wgsl = build_fragment_wgsl(&im2d_combiner_state(texture.is_some()));
        let fs = self.get_or_create_shader(gpu, ShaderStage::Fragment, &fs_wgsl);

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
            uniform_bytes: Vec::new(),
            vertex_count: verts.len() as u32,
            index_count: expanded_indices.len() as u32,
            first_vertex: 0,
            first_index: 0,
        };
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
        if vertex_bytes.is_empty() || vertex_count == 0 {
            return;
        }
        let (out_topology, expanded_indices) =
            convert_topology_to_triangles(prim, indices, vertex_count);
        if expanded_indices.is_empty() {
            return;
        }

        let vs = self.get_or_create_shader(gpu, ShaderStage::Vertex, vs_wgsl);
        let fs = self.get_or_create_shader(gpu, ShaderStage::Fragment, fs_wgsl);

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
            textures: textures.to_vec(),
            uniform_bytes: uniforms.to_vec(),
            vertex_count,
            index_count: expanded_indices.len() as u32,
            first_vertex: 0,
            first_index: 0,
        };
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
        fn create_texture(&mut self, _desc: TextureDesc) -> TextureId {
            self.created_textures += 1;
            TextureId(self.alloc_id())
        }
        fn upload_texture_data(&mut self, _id: TextureId, _mip_level: u32, _data: &[u8]) {}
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
