//! Xbox D3D8 draw-call shims (`DrawVertices`, `DrawIndexedVertices`, `*UP`).

use std::sync::Arc;

use b3_gpu_bridge::encoder::{DrawMaterial, GpuBridge, GuestSurface, Im2dVertex};
use b3_gpu_bridge::texture::XboxTexFormat;
use b3_platform::gpu::{
    AddressMode, BlendFactor, CullMode, MipFilter, PrimitiveTopology, SamplerDesc, TextureId,
    VertexAttribute, VertexFormat, VertexLayout,
};
use b3_runtime::{Abi, DispatchTable, GuestMemory, read_stack_arg, return_with_abi};

use crate::D3d8Context;
use crate::pushbuffer::{
    build_fixed_vertex_uniforms_with_mem, build_render_state_key, d3d_primitive_to_xbox,
    default_fs_wgsl, default_vs_wgsl, flush_pending_guest_pushbuffer,
};

const S_OK: u32 = 0;
const D3DFMT_INDEX32: u32 = 102;

/// A programmable handle is a tagged pointer, not a bitfield of FVF attributes.
/// The XDK 5849 VS object has sixteen stream declarations at +0x10. Bind the
/// declared stream-zero attributes at the bridge locations. The packed normal
/// (0x16) stays in its original DWORD until the vertex shader decodes it.
fn shader_layout(mem: &GuestMemory, handle: u32, stride: u32) -> Option<VertexLayout> {
    if handle & 1 == 0 {
        return None;
    }
    let base = (handle & !1).checked_add(0x10)?;
    let attribute = |slot: u32, location, code, format, size| {
        let addr = base.checked_add(slot * 16)?;
        if mem.read_u32(addr.checked_add(4)?).ok()? != 0
            || mem.read_u32(addr.checked_add(12)?).ok()? != code
        {
            return None;
        }
        let offset = mem.read_u32(addr + 8).ok()?;
        (offset.checked_add(size)? <= stride).then_some(VertexAttribute {
            location,
            offset,
            format,
        })
    };
    let position = attribute(0, 0, 0x32, VertexFormat::Float3, 12)
        .or_else(|| attribute(0, 0, 0x42, VertexFormat::Float4, 16))?;
    let mut attributes = vec![position];
    if let Some(normal) = attribute(2, 1, 0x16, VertexFormat::Uint, 4) {
        attributes.push(normal);
    }
    if let Some(color) = attribute(3, 2, 0x40, VertexFormat::Unorm8x4, 4) {
        attributes.push(color);
    }
    for i in 0..4 {
        let Some(uv) = attribute(9 + i, 3 + i, 0x22, VertexFormat::Float2, 8) else {
            break;
        };
        attributes.push(uv);
    }
    Some(VertexLayout { stride, attributes })
}

fn vertex_layout(mem: &GuestMemory, handle: u32, stride: u32) -> VertexLayout {
    if handle & 1 == 0 {
        return vertex_layout_from_fvf(handle, stride);
    }
    shader_layout(mem, handle, stride).unwrap_or_else(|| vertex_layout_from_fvf(0, stride))
}

/// Builds a fixed-function layout matching the locations in `b3_gpu_bridge::fixed_func`.
fn vertex_layout_from_fvf(fvf: u32, stride: u32) -> VertexLayout {
    let effective_stride = stride.max(12);
    let mut attributes = Vec::with_capacity(4);
    let (pos_fmt, mut offset) = if (fvf & 0x0E) == 0x04 && effective_stride >= 16 {
        (VertexFormat::Float4, 16u32)
    } else {
        (VertexFormat::Float3, 12u32)
    };
    attributes.push(VertexAttribute {
        location: 0,
        offset: 0,
        format: pos_fmt,
    });

    if (fvf & 0x0010) != 0 && offset + 12 <= effective_stride {
        attributes.push(VertexAttribute {
            location: 1,
            offset,
            format: VertexFormat::Float3,
        });
        offset += 12;
    }
    if (fvf & 0x0040) != 0 && offset + 4 <= effective_stride {
        attributes.push(VertexAttribute {
            location: 2,
            offset,
            format: VertexFormat::Unorm8x4,
        });
        offset += 4;
    }
    if (fvf & 0x0080) != 0 && offset + 4 <= effective_stride {
        // Specular color present — skip offset so UV0 aligns properly.
        offset += 4;
    }
    let num_uvs = ((fvf >> 8) & 0x0F).min(4);
    for i in 0..num_uvs {
        if offset + 8 <= effective_stride {
            attributes.push(VertexAttribute {
                location: 3 + i,
                offset,
                format: VertexFormat::Float2,
            });
            offset += 8;
        }
    }

    VertexLayout {
        stride: effective_stride,
        attributes,
    }
}

/// XDK-created VBs store a physical offset, and the retail lock path writes
/// through its 0x80000000 mapping. Packed mesh resources use direct addresses.
/// HLE allocations already record their actual address in the resource table.
fn vertex_stream_data(
    mem: &GuestMemory,
    st: &crate::D3d8HleState,
    vb: u32,
) -> Result<u32, b3_runtime::MemFault> {
    if let Some(info) = st.resources.get(&vb) {
        return Ok(info.data_va);
    }
    let common = mem.read_u32(vb)?;
    let data = mem.read_u32(vb.wrapping_add(4))?;
    if common & 0x0107_0000 == 0x0100_0000 && (1..0x1000_0000).contains(&data) {
        Ok(data | 0x8000_0000)
    } else {
        Ok(data)
    }
}

/// The damage program declares SHORT2 matrix offsets and normalized BYTE4
/// blend weights on stream one. Interleave those two DWORDs for the bridge's
/// single vertex buffer. Regular cars use stream zero alone.
fn mesh_layout(
    mem: &GuestMemory,
    st: &crate::D3d8HleState,
    stride: u32,
    first_vertex: u32,
    bytes: &mut Vec<u8>,
) -> VertexLayout {
    let handle = st.active_vertex_shader;
    let mut layout = vertex_layout(mem, handle, stride);
    let (vb, second_stride) = st.vertex_streams[1];
    if handle & 1 == 0 || vb == 0 || second_stride != 8 || stride == 0 {
        return layout;
    }
    let Some(decl) = (handle & !1).checked_add(0x10 + 4 * 16) else {
        return layout;
    };
    let field = |offset| {
        decl.checked_add(offset)
            .and_then(|addr| mem.read_u32(addr).ok())
    };
    if field(4) != Some(1)
        || field(8) != Some(0)
        || field(12) != Some(0x25)
        || field(20) != Some(1)
        || field(24) != Some(4)
        || field(28) != Some(0x44)
    {
        return layout;
    }
    let data = vertex_stream_data(mem, st, vb)
        .ok()
        .filter(|&p| p != 0)
        .and_then(|p| p.checked_add(first_vertex.checked_mul(second_stride)?));
    let Some(data) = data else {
        return layout;
    };
    let count = bytes.len() / stride as usize;
    let mut second = vec![0; count * 8];
    if mem.read_bytes(data, &mut second).is_err() {
        return layout;
    }
    let mut merged = Vec::with_capacity(bytes.len() + second.len());
    for (vertex, skin) in bytes
        .chunks_exact(stride as usize)
        .zip(second.as_chunks::<8>().0)
    {
        merged.extend_from_slice(vertex);
        merged.extend_from_slice(skin);
    }
    layout.attributes.extend([
        VertexAttribute {
            location: 7,
            offset: stride,
            format: VertexFormat::Uint,
        },
        VertexAttribute {
            location: 8,
            offset: stride + 4,
            format: VertexFormat::Unorm8x4,
        },
    ]);
    layout.stride = stride + 8;
    *bytes = merged;
    layout
}

fn read_palette(mem: &GuestMemory, palette: u32) -> Option<[[u8; 4]; 256]> {
    if palette == 0 {
        return None;
    }
    let data = mem.read_u32(palette.checked_add(4)?).ok()?;
    if data == 0 {
        return None;
    }
    let mut colors = [[0; 4]; 256];
    mem.read_bytes(data, colors.as_flattened_mut()).ok()?;
    Some(colors)
}

#[derive(Clone, Copy)]
struct TextureView {
    data: u32,
    width: u32,
    height: u32,
    format: XboxTexFormat,
    levels: u32,
}

impl TextureView {
    fn byte_len(&self) -> usize {
        (0..self.levels)
            .map(|n| {
                self.format
                    .level_size((self.width >> n).max(1), (self.height >> n).max(1))
            })
            .sum()
    }
}

fn bind_texture(
    mem: &GuestMemory,
    bridge: &mut GpuBridge,
    gpu: &mut dyn b3_platform::gpu::GpuDevice,
    view: TextureView,
    palette: u32,
    scratch: &mut Vec<u8>,
) -> Option<TextureId> {
    let TextureView {
        data,
        width,
        height,
        format,
        levels,
    } = view;
    if let Some(id) = bridge.sample_render_target(GuestSurface::flat(data, width, height)) {
        return Some(id);
    }
    // One scratch allocation per device. Reread the guest bytes on every
    // bind so texture edits and palette animation are visible immediately.
    let len = view.byte_len();
    if scratch.len() < len {
        scratch.resize(len, 0);
    }
    let raw = &mut scratch[..len];
    mem.read_bytes(data, raw).ok()?;
    let colors = if format == XboxTexFormat::P8 {
        read_palette(mem, palette)
    } else {
        None
    };
    bridge
        .upload_guest_mips(
            gpu,
            data,
            width,
            height,
            format,
            levels,
            raw,
            colors.as_ref(),
        )
        .ok()
}

fn sampler(states: &[u32; 32]) -> SamplerDesc {
    let address = std::array::from_fn(|i| match states[i] {
        2 => AddressMode::Mirror,
        3 | 4 => AddressMode::Clamp,
        _ => AddressMode::Repeat,
    });
    let mip_filter = match states[5] {
        1 => MipFilter::Nearest,
        2 => MipFilter::Linear,
        _ => MipFilter::Disabled,
    };
    let bias = f32::from_bits(states[6]);
    SamplerDesc {
        address,
        linear_mag: states[3] >= 2,
        linear_min: states[4] >= 2,
        mip_filter,
        max_anisotropy: if states[3] == 3 || states[4] == 3 {
            states[8].clamp(1, 4) as u8
        } else {
            1
        },
        lod_bias_bits: if bias.is_finite() {
            bias.clamp(-16.0, 16.0).to_bits()
        } else {
            0
        },
    }
}

fn prepare_shaders(
    mem: &GuestMemory,
    st: &mut crate::D3d8HleState,
    layout: &VertexLayout,
    bridge: &mut GpuBridge,
    gpu: &mut dyn b3_platform::gpu::GpuDevice,
) -> DrawMaterial {
    let material = crate::material::resolve(mem, st, layout, bridge);
    let mut textures = Vec::new();
    let mut samplers = Vec::new();
    for (stage, (&texture, &palette)) in
        st.bound_textures.iter().zip(&st.bound_palettes).enumerate()
    {
        if texture == 0
            || material
                .as_ref()
                .is_some_and(|m| m.stages & (1 << stage) == 0)
        {
            continue;
        }
        let cube = material
            .as_ref()
            .and_then(|m| m.cube)
            .filter(|_| stage == 1);
        let id = if texture == st.back_buffer_va {
            back_buffer(st).and_then(|surface| bridge.sample_render_target(surface))
        } else {
            cube.or_else(|| {
                let view = resolve_guest_d3d_texture(mem, texture)?;
                bind_texture(mem, bridge, gpu, view, palette, &mut st.texture_bytes)
            })
        };
        if let Some(id) = id {
            textures.push(id);
            samplers.push(sampler(&st.tex_stage_states[stage]));
        }
    }
    if let Some(program) = material
        && textures.len() == program.stages.count_ones() as usize
    {
        return DrawMaterial {
            vs_wgsl: program.vs_wgsl,
            fs_wgsl: program.fs_wgsl,
            uniforms: program.uniforms,
            textures,
            samplers,
        };
    }
    DrawMaterial {
        vs_wgsl: default_vs_wgsl(st, layout).into(),
        fs_wgsl: default_fs_wgsl(st).into(),
        uniforms: build_fixed_vertex_uniforms_with_mem(st, mem),
        textures,
        samplers,
    }
}

fn resolve_guest_d3d_texture(mem: &GuestMemory, tex_va: u32) -> Option<TextureView> {
    if tex_va == 0 {
        return None;
    }
    let common = mem.read_u32(tex_va).ok()?;
    if (common & 0x000C_0000) == 0 {
        return None;
    }
    let data_va = mem.read_u32(tex_va.wrapping_add(4)).ok()?;
    let fmt_dw = mem.read_u32(tex_va.wrapping_add(12)).ok()?;
    if data_va == 0 || fmt_dw == 0 {
        return None;
    }
    let color_fmt = (fmt_dw >> 8) & 0xFF;
    let is_linear = matches!(color_fmt, 0x10 | 0x11 | 0x12 | 0x1E | 0x24 | 0x25);
    let (width, height) = if is_linear {
        let size_dw = mem.read_u32(tex_va.wrapping_add(16)).unwrap_or(0);
        if size_dw != 0 {
            ((size_dw & 0x0FFF) + 1, ((size_dw >> 12) & 0x0FFF) + 1)
        } else {
            (1u32 << ((fmt_dw >> 20) & 0xF), 1u32 << ((fmt_dw >> 24) & 0xF))
        }
    } else {
        (1u32 << ((fmt_dw >> 20) & 0xF), 1u32 << ((fmt_dw >> 24) & 0xF))
    };
    if width < 2 || height < 2 || width > 2048 || height > 2048 {
        return None;
    }
    let format = match color_fmt {
        0x0C => XboxTexFormat::Dxt1,
        0x0E => XboxTexFormat::Dxt3,
        0x0F => XboxTexFormat::Dxt5,
        0x06 => XboxTexFormat::A8R8G8B8,
        0x07 => XboxTexFormat::X8R8G8B8,
        0x05 => XboxTexFormat::R5G6B5,
        0x02 => XboxTexFormat::A1R5G5B5,
        0x04 => XboxTexFormat::A4R4G4B4,
        0x0B => XboxTexFormat::P8,
        0x11 => XboxTexFormat::LinearR5G6B5,
        0x12 => XboxTexFormat::LinearA8R8G8B8,
        0x28 => XboxTexFormat::V8U8,
        0x24 => XboxTexFormat::Yuy2,
        _ => return None,
    };
    let levels = if is_linear {
        1
    } else {
        ((fmt_dw >> 16) & 15).clamp(1, width.max(height).ilog2() + 1)
    };
    Some(TextureView {
        data: data_va,
        width,
        height,
        format,
        levels,
    })
}

/// Pretransformed XYZRHW | DIFFUSE | TEX4. The Race filter draws two
/// halves with different UV offsets into its scratch image and back again.
pub(crate) const FVF_SCREEN: u32 = 0x444;

fn back_buffer(st: &crate::D3d8HleState) -> Option<GuestSurface> {
    let info = st.resources.get(&st.back_buffer_va)?;
    Some(GuestSurface::flat(info.data_va, info.width, info.height))
}

fn coordinate_scale(mem: &GuestMemory, st: &crate::D3d8HleState, texture: u32) -> Option<[f32; 2]> {
    if texture == st.back_buffer_va && texture != 0 {
        let surface = back_buffer(st)?;
        return Some([surface.width as f32, surface.height as f32]);
    }
    let view = resolve_guest_d3d_texture(mem, texture)?;
    // Linear textures are addressed in texels, swizzled textures in [0,1].
    if matches!(
        view.format,
        XboxTexFormat::LinearA8R8G8B8 | XboxTexFormat::LinearR5G6B5 | XboxTexFormat::Yuy2
    ) {
        Some([view.width as f32, view.height as f32])
    } else {
        Some([1., 1.])
    }
}

fn prepare_screen_vertices(
    mem: &GuestMemory,
    st: &crate::D3d8HleState,
    bridge: &GpuBridge,
    bytes: &mut [u8],
) {
    let (width, height) = bridge.target_size();
    let scales = st
        .bound_textures
        .map(|texture| coordinate_scale(mem, st, texture).unwrap_or([1., 1.]));
    for vertex in bytes.as_chunks_mut::<52>().0 {
        let (v, _) = vertex.as_chunks_mut::<4>();
        let [x, y, z, rhw] = std::array::from_fn(|i| f32::from_le_bytes(v[i]));
        let w = if rhw.is_finite() && rhw != 0. {
            rhw.recip()
        } else {
            1.
        };
        let pos = [
            (x * 2. / width as f32 - 1.) * w,
            (1. - y * 2. / height as f32) * w,
            z * w,
            w,
        ];
        for (dest, component) in v[..4].iter_mut().zip(pos) {
            *dest = component.to_le_bytes();
        }
        for (uv, scale) in v[5..].iter_mut().zip(scales.as_flattened()) {
            *uv = (f32::from_le_bytes(*uv) / scale).to_le_bytes();
        }
    }
}

/// SET_VERTEX_DATA2F_M writes texel coordinates into v9..v12 and emits
/// a vertex when the second component of v0 is written. The screen shaders
/// pass v0 and the UV pairs straight through, without a viewport transform.
pub(crate) fn draw_immediate(
    mem: &GuestMemory,
    st: &mut crate::D3d8HleState,
    bridge: &mut GpuBridge,
    gpu: &mut dyn b3_platform::gpu::GpuDevice,
    prim: b3_gpu_bridge::encoder::XboxPrimitiveType,
    vertices: &[[[f32; 2]; 5]],
) {
    if vertices.is_empty() || st.active_vertex_shader & 1 == 0 || st.active_pixel_shader == 0 {
        return;
    }
    let (width, height) = bridge.target_size();
    let mut layout = VertexLayout {
        stride: 12,
        attributes: vec![VertexAttribute {
            location: 0,
            offset: 0,
            format: VertexFormat::Float3,
        }],
    };
    let mut scales = Vec::new();
    for (stage, &texture) in st.bound_textures.iter().enumerate() {
        if texture == 0 {
            continue;
        }
        let Some([w, h]) = coordinate_scale(mem, st, texture) else {
            return;
        };
        let offset = layout.stride;
        layout.attributes.push(VertexAttribute {
            location: stage as u32 + 3,
            offset,
            format: VertexFormat::Float2,
        });
        layout.stride += 8;
        scales.push((stage + 1, w, h));
    }
    let mut bytes = Vec::with_capacity(vertices.len() * layout.stride as usize);
    for v in vertices {
        let [x, y] = v[0];
        for component in [
            x * 2.0 / width as f32 - 1.0,
            1.0 - y * 2.0 / height as f32,
            0.0,
        ] {
            bytes.extend_from_slice(&component.to_le_bytes());
        }
        for &(i, w, h) in &scales {
            bytes.extend_from_slice(&(v[i][0] / w).to_le_bytes());
            bytes.extend_from_slice(&(v[i][1] / h).to_le_bytes());
        }
    }
    let mut rs = build_render_state_key(st, PrimitiveTopology::TriangleList);
    rs.depth_test = false;
    rs.depth_write = false;
    rs.cull = CullMode::None;
    if st.render_target_va == st.back_buffer_va
        && let Some(surface) = back_buffer(st)
    {
        bridge.begin_display_surface(gpu, surface);
    }
    let material = prepare_shaders(mem, st, &layout, bridge, gpu);
    bridge.submit_material(
        gpu,
        prim,
        &bytes,
        layout,
        None,
        vertices.len() as u32,
        material,
        &rs,
    );
}

/// A track mesh can reference a small slice near the end of a shared VB.
/// Stream just that span and apply the same offset to every vertex stream.
/// A repeated index in a strip is a degenerate triangle and stays in order.
fn rebase_indices(indices: &mut [u16]) -> (u32, u32) {
    let Some(&lo) = indices.iter().min() else {
        return (0, 0);
    };
    let hi = indices.iter().copied().max().unwrap_or(lo);
    if lo != 0 {
        for i in indices {
            *i -= lo;
        }
    }
    (u32::from(lo), u32::from(hi - lo) + 1)
}

fn read_u16_indices(
    mem: &GuestMemory,
    va: u32,
    count: u32,
    index_format: u32,
) -> Result<Vec<u16>, b3_runtime::MemFault> {
    if va == 0 || count == 0 {
        return Ok(Vec::new());
    }
    if index_format == D3DFMT_INDEX32 {
        let mut raw = vec![0u8; (count as usize) * 4];
        mem.read_bytes(va, &mut raw)?;
        Ok(raw
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as u16)
            .collect())
    } else {
        let mut raw = vec![0u8; (count as usize) * 2];
        mem.read_bytes(va, &mut raw)?;
        Ok(raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect())
    }
}

/// A draw number alone can land on a cubemap face or a clipped mesh as loading
/// time varies. Filter by guest surface and optionally by tagged VS handle.
/// With an "f" prefix, match the upcoming presentation like B3_DUMP_FRAME.
enum CaptureStart {
    Draw(u32),
    Present(u64),
}

struct DrawDump {
    first: CaptureStart,
    target: Option<u32>,
    vertex_shader: Option<u32>,
    path: Option<String>,
    next: u32,
}

impl DrawDump {
    fn parse(raw: &str) -> Option<Self> {
        let (selector, path) = raw.split_once(':')?;
        let mut parts = selector.split('@');
        let index = parts.next()?.trim();
        let first = match index.strip_prefix('f') {
            Some(frame) => CaptureStart::Present(frame.parse().ok()?),
            None => CaptureStart::Draw(index.parse().ok()?),
        };
        let parse_hex = |va: &str| {
            let va = va.trim();
            let hex = va
                .strip_prefix("0x")
                .or_else(|| va.strip_prefix("0X"))
                .unwrap_or(va);
            u32::from_str_radix(hex, 16)
        };
        let target = parts.next().map(parse_hex).transpose().ok()?;
        let vertex_shader = parts.next().map(parse_hex).transpose().ok()?;
        if parts.next().is_some() || path.trim().is_empty() {
            return None;
        }
        Some(Self {
            first,
            target,
            vertex_shader,
            path: Some(path.trim().to_owned()),
            next: 0,
        })
    }

    fn select(&mut self, st: &crate::D3d8HleState, drawable: bool) -> Option<(u32, String)> {
        self.path.as_ref()?;
        let index = self.next;
        self.next = self.next.saturating_add(1);
        let ready = match self.first {
            CaptureStart::Present(frame) => st.frame_count.saturating_add(1) >= frame,
            CaptureStart::Draw(first) if self.target.is_some() => index >= first,
            CaptureStart::Draw(first) => index == first,
        };
        if ready
            && drawable
            && self.target.is_none_or(|rt| rt == st.render_target_va)
            && self
                .vertex_shader
                .is_none_or(|vs| vs == st.active_vertex_shader)
        {
            return self.path.take().map(|path| (index, path));
        }
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn dump_3d_draw(
    draw_idx: u32,
    path: &str,
    mem: &GuestMemory,
    st: &crate::D3d8HleState,
    prim_type: u32,
    index_count: u32,
    idx_va: u32,
    vb_va: u32,
    data_va: u32,
    offset: u32,
    stride: u32,
    vbytes: &[u8],
    indices: &[u16],
    uniforms: &[u8],
    vs_wgsl: &str,
    fs_wgsl: &str,
    rs_key: &b3_gpu_bridge::encoder::RenderStateKey,
) {
    use std::fmt::Write;
    let mut out = String::with_capacity(8192);
    let _ = writeln!(out, "=== B3_DUMP_3D draw={draw_idx} ===");
    let _ = writeln!(
        out,
        "frame={} render_target={:#010X} depth_stencil={:#010X}",
        st.frame_count, st.render_target_va, st.depth_stencil_va
    );
    let _ = writeln!(
        out,
        "prim={prim_type} ic={index_count} idx_va={idx_va:#010X} vb0={vb_va:#010X} data_va={data_va:#010X} stride={stride} vertex_offset={offset}"
    );
    let _ = writeln!(
        out,
        "vs={:#010X} ps={:#010X} viewport={:?}",
        st.active_vertex_shader, st.active_pixel_shader, st.viewport
    );
    let _ = writeln!(
        out,
        "render_state: cull={:?} depth_test={} depth_write={} depth_op={:?} blend={} src={:?} dst={:?}",
        rs_key.cull,
        rs_key.depth_test,
        rs_key.depth_write,
        rs_key.depth_op,
        rs_key.blend_enabled,
        rs_key.src_blend,
        rs_key.dst_blend
    );
    for (stage, &tva) in st.bound_textures.iter().enumerate() {
        let info = resolve_guest_d3d_texture(mem, tva)
            .map(|v| {
                format!(
                    "data={:#010X} {}x{} {:?} levels={} bytes={}",
                    v.data,
                    v.width,
                    v.height,
                    v.format,
                    v.levels,
                    v.byte_len()
                )
            })
            .unwrap_or_else(|| "none".to_string());
        let _ = writeln!(out, "tex[{stage}]: va={tva:#010X} ({info})");
    }

    let _ = writeln!(
        out,
        "present={} streams={:08X?}",
        st.frame_count.saturating_add(1),
        &st.vertex_streams[..2]
    );
    let _ = writeln!(out, "\n--- global matrices 0x004D6670..0x004D67B0 ---");
    for m_idx in 0..5u32 {
        let base = 0x004D_6670u32 + m_idx * 0x40;
        let _ = writeln!(out, "  mat @ {base:#010X}:");
        for r in 0..4u32 {
            let rb = base + r * 16;
            let f0 = f32::from_bits(mem.read_u32(rb).unwrap_or(0));
            let f1 = f32::from_bits(mem.read_u32(rb + 4).unwrap_or(0));
            let f2 = f32::from_bits(mem.read_u32(rb + 8).unwrap_or(0));
            let f3 = f32::from_bits(mem.read_u32(rb + 12).unwrap_or(0));
            let _ = writeln!(out, "    r{r}: [{f0:.9}, {f1:.9}, {f2:.9}, {f3:.9}]");
        }
    }
    let _ = writeln!(out, "\n--- non-zero D3D__VertexShaderConstants (0x0035FDF8) ---");
    for r in 0..192u32 {
        let base = 0x0035_FDF8u32 + r * 16;
        let x = f32::from_bits(mem.read_u32(base).unwrap_or(0));
        let y = f32::from_bits(mem.read_u32(base + 4).unwrap_or(0));
        let z = f32::from_bits(mem.read_u32(base + 8).unwrap_or(0));
        let w = f32::from_bits(mem.read_u32(base + 12).unwrap_or(0));
        if x != 0.0 || y != 0.0 || z != 0.0 || w != 0.0 {
            let _ = writeln!(out, "  c[{r:3}] = [{x:.9}, {y:.9}, {z:.9}, {w:.9}]");
        }
    }

    let mut wvp = [0.0f32; 16];
    if uniforms.len() >= crate::material::VERTEX_BANK_BYTES {
        let _ = writeln!(
            out,
            "\n--- programmable shader constants (ps stage C0/C1 and final) ---"
        );
        let offset = crate::material::VERTEX_BANK_BYTES;
        for (i, row) in uniforms[offset..]
            .as_chunks::<16>()
            .0
            .iter()
            .take(18)
            .enumerate()
        {
            let values: [f32; 4] = std::array::from_fn(|j| {
                f32::from_le_bytes(row[j * 4..j * 4 + 4].try_into().unwrap())
            });
            let _ = writeln!(out, "  stage {} C{} = {values:.5?}", i / 2, i % 2);
        }
        for (i, slot) in wvp.iter_mut().enumerate() {
            let off = 112 * 16 + ((i % 4) * 4 + i / 4) * 4;
            *slot = f32::from_le_bytes(uniforms[off..off + 4].try_into().unwrap());
        }
    } else if uniforms.len() >= 64 {
        for (i, slot) in wvp.iter_mut().enumerate() {
            *slot = f32::from_le_bytes(uniforms[i * 4..i * 4 + 4].try_into().unwrap());
        }
    }
    let _ = writeln!(out, "\n--- uploaded wvp (WGSL column-major) ---");
    for r in 0..4 {
        let _ = writeln!(
            out,
            "  row{r} = [{:.9}, {:.9}, {:.9}, {:.9}]",
            wvp[r],
            wvp[4 + r],
            wvp[8 + r],
            wvp[12 + r]
        );
    }

    let stride_usize = stride as usize;
    let sample_n = (vbytes.len() / stride_usize.max(1)).min(6);
    let mut in_ndc = 0usize;
    let _ = writeln!(out, "\n--- first {sample_n} vertices + clip/NDC ---");
    for v in 0..sample_n {
        let off = v * stride_usize;
        if off + 12 > vbytes.len() {
            break;
        }
        let x = f32::from_le_bytes(vbytes[off..off + 4].try_into().unwrap());
        let y = f32::from_le_bytes(vbytes[off + 4..off + 8].try_into().unwrap());
        let z = f32::from_le_bytes(vbytes[off + 8..off + 12].try_into().unwrap());
        // WGSL: out.position = uniforms.world_view_proj * vec4(x, y, z, 1.0)
        let cx = wvp[0] * x + wvp[4] * y + wvp[8] * z + wvp[12];
        let cy = wvp[1] * x + wvp[5] * y + wvp[9] * z + wvp[13];
        let cz = wvp[2] * x + wvp[6] * y + wvp[10] * z + wvp[14];
        let cw = wvp[3] * x + wvp[7] * y + wvp[11] * z + wvp[15];
        let (nx, ny, nz, ok) = if cw.abs() > 1e-6 {
            let nx = cx / cw;
            let ny = cy / cw;
            let nz = cz / cw;
            let ok = cw > 0.0 && nx.abs() <= 1.0 && ny.abs() <= 1.0 && (0.0..=1.0).contains(&nz);
            (nx, ny, nz, ok)
        } else {
            (f32::NAN, f32::NAN, f32::NAN, false)
        };
        if ok {
            in_ndc += 1;
        }
        let _ = writeln!(
            out,
            "  v[{v}]: pos=({x:.3},{y:.3},{z:.3}) clip=({cx:.3},{cy:.3},{cz:.3},{cw:.3}) ndc=({nx:.3},{ny:.3},{nz:.3}) {}",
            if ok { "IN_NDC" } else { "CLIPPED" }
        );
    }
    let idx_n = indices.len().min(12);
    let guest_indices: Vec<_> = indices[..idx_n]
        .iter()
        .map(|&i| u32::from(i) + offset)
        .collect();
    let _ = writeln!(out, "\n--- first {idx_n} indices: {guest_indices:?} ---");
    let vs_ptr = st.active_vertex_shader & !1;
    if (st.active_vertex_shader & 1) != 0 && vs_ptr >= 0x0001_0000 {
        let count = mem.read_u32(vs_ptr.wrapping_add(12)).unwrap_or(0).min(680);
        let _ = writeln!(
            out,
            "\n--- VS_OBJ @ {vs_ptr:#010X} ({count} program DWORDs) ---"
        );
        for i in 0..69 + count {
            let w = mem.read_u32(vs_ptr.wrapping_add(i * 4)).unwrap_or(0);
            if i % 4 == 0 {
                let _ = write!(out, "  +{:#04x}:", i * 4);
            }
            let _ = write!(out, " {w:#010X}");
            if i % 4 == 3 {
                let _ = writeln!(out);
            }
        }
    }
    let _ = writeln!(out, "\n--- vs_wgsl ---\n{vs_wgsl}");
    let _ = writeln!(out, "\n--- fs_wgsl ---\n{fs_wgsl}");

    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(err) = std::fs::write(path, out) {
        eprintln!("DUMP_3D draw={draw_idx} failed to write {path}: {err}");
        return;
    }
    eprintln!("DUMP_3D draw={draw_idx} path={path} in_ndc={in_ndc}/{sample_n}");
}

/// Registers all Xbox D3D8 draw-call shims into `table`.
pub fn register(table: &mut DispatchTable, ctx: Arc<D3d8Context>) {
    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_DrawVertices",
            Arc::new(move |cpu, mem, _| {
                // (PrimitiveType, StartVertex, VertexCount)
                let prim_type = read_stack_arg(cpu, mem, 0)?;
                let start_vertex = read_stack_arg(cpu, mem, 1)?;
                let vertex_count = read_stack_arg(cpu, mem, 2)?;

                flush_pending_guest_pushbuffer(mem, &c)?;

                if vertex_count > 0 {
                    let mut st = c.state.lock().unwrap();
                    let (vb_va, stride) = st.vertex_streams[0];
                    if vb_va != 0 && stride > 0 {
                        let data_va = vertex_stream_data(mem, &st, vb_va)?;
                        let start_byte = start_vertex.saturating_mul(stride);
                        let byte_len = vertex_count.saturating_mul(stride) as usize;
                        let mut vbytes = vec![0u8; byte_len];
                        mem.read_bytes(data_va.wrapping_add(start_byte), &mut vbytes)?;

                        let prim = d3d_primitive_to_xbox(prim_type);
                        let layout = mesh_layout(mem, &st, stride, start_vertex, &mut vbytes);
                        let rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                        let mut bridge = c.bridge.lock().unwrap();
                        let mut gpu = c.gpu.lock().unwrap();
                        let material =
                            prepare_shaders(mem, &mut st, &layout, &mut bridge, &mut *gpu);
                        bridge.submit_material(
                            &mut *gpu,
                            prim,
                            &vbytes,
                            layout,
                            None,
                            vertex_count,
                            material,
                            &rs_key,
                        );
                    }
                }

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        let dump = std::env::var("B3_DUMP_3D")
            .ok()
            .and_then(|raw| DrawDump::parse(&raw))
            .map(std::sync::Mutex::new);
        table.register_native_symbol(
            "D3DDevice_DrawIndexedVertices",
            Arc::new(move |cpu, mem, _| {
                // (PrimitiveType, IndexCount, pIndexData)
                let prim_type = read_stack_arg(cpu, mem, 0)?;
                let index_count = read_stack_arg(cpu, mem, 1)?;
                let p_index_data = read_stack_arg(cpu, mem, 2)?;

                flush_pending_guest_pushbuffer(mem, &c)?;

                if index_count > 0 {
                    let mut st = c.state.lock().unwrap();
                    let idx_va = if p_index_data != 0 {
                        p_index_data
                    } else if st.indices_va != 0 {
                        st.resources
                            .get(&st.indices_va)
                            .map(|info| info.data_va)
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    let mut indices = read_u16_indices(mem, idx_va, index_count, 0)?;
                    let (vb_va, stride) = st.vertex_streams[0];
                    let drawable = vb_va != 0 && stride > 0 && !indices.is_empty();
                    let capture = dump
                        .as_ref()
                        .and_then(|d| d.lock().unwrap().select(&st, drawable));
                    if drawable {
                        let (offset, vertex_count) = rebase_indices(&mut indices);
                        let first_vertex = st.indices_base.wrapping_add(offset);
                        let data_va = vertex_stream_data(mem, &st, vb_va)?;
                        let base_byte = first_vertex.wrapping_mul(stride);
                        let byte_len = vertex_count.saturating_mul(stride) as usize;
                        let mut vbytes = vec![0u8; byte_len];
                        mem.read_bytes(data_va.wrapping_add(base_byte), &mut vbytes)?;

                        let prim = d3d_primitive_to_xbox(prim_type);
                        let layout = mesh_layout(mem, &st, stride, first_vertex, &mut vbytes);
                        let rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                        let mut bridge = c.bridge.lock().unwrap();
                        let mut gpu = c.gpu.lock().unwrap();
                        let material =
                            prepare_shaders(mem, &mut st, &layout, &mut bridge, &mut *gpu);
                        if let Some((index, path)) = capture {
                            dump_3d_draw(
                                index,
                                &path,
                                mem,
                                &st,
                                prim_type,
                                index_count,
                                idx_va,
                                vb_va,
                                data_va.wrapping_add(base_byte),
                                offset,
                                layout.stride,
                                &vbytes,
                                &indices,
                                &material.uniforms,
                                material.vs_wgsl.as_ref(),
                                material.fs_wgsl.as_ref(),
                                &rs_key,
                            );
                        }
                        bridge.submit_material(
                            &mut *gpu,
                            prim,
                            &vbytes,
                            layout,
                            Some(&indices),
                            vertex_count,
                            material,
                            &rs_key,
                        );
                    }
                }

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_DrawVerticesUP",
            Arc::new(move |cpu, mem, _| {
                // (PrimitiveType, VertexCount, pVertexStreamZeroData, VertexStreamZeroStride)
                let prim_type = read_stack_arg(cpu, mem, 0)?;
                let vertex_count = read_stack_arg(cpu, mem, 1)?;
                let vb_ptr = read_stack_arg(cpu, mem, 2)?;
                let stride = read_stack_arg(cpu, mem, 3)?;

                flush_pending_guest_pushbuffer(mem, &c)?;

                if vertex_count > 0 && vb_ptr != 0 && stride > 0 {
                    let byte_len = vertex_count.saturating_mul(stride) as usize;
                    let mut vbytes = vec![0u8; byte_len];
                    mem.read_bytes(vb_ptr, &mut vbytes)?;

                    let mut st = c.state.lock().unwrap();
                    let prim = d3d_primitive_to_xbox(prim_type);
                    let mut rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                    let mut bridge = c.bridge.lock().unwrap();
                    let mut gpu = c.gpu.lock().unwrap();
                    // Im2D uses (x, y, u, v, ARGB, pad). The sky also has a
                    // 24-byte stream but declares xyz, color and one UV pair.
                    let declared = shader_layout(mem, st.active_vertex_shader, stride);
                    if st.active_vertex_shader == FVF_SCREEN && stride == 52 {
                        prepare_screen_vertices(mem, &st, &bridge, &mut vbytes);
                        rs_key.depth_test = false;
                        rs_key.depth_write = false;
                        rs_key.cull = CullMode::None;
                    }
                    if stride == 24 && declared.is_none() {
                        let resolved_tex = resolve_guest_d3d_texture(mem, st.bound_textures[0])
                            .or_else(|| {
                                let fallback_va = mem.read_u32(0x004A_1B78).unwrap_or(0);
                                resolve_guest_d3d_texture(mem, fallback_va)
                            });
                        let bound_tex = resolved_tex.and_then(|view| {
                            bind_texture(
                                mem,
                                &mut bridge,
                                &mut *gpu,
                                view,
                                st.bound_palettes[0],
                                &mut st.texture_bytes,
                            )
                        });
                        let tex_wh = resolved_tex
                            .map(|v| (v.width as f32, v.height as f32))
                            .unwrap_or((1.0, 1.0));
                        let has_tex = bound_tex.is_some();
                        if matches!(st.frame_count, 1739 | 2089) { eprintln!("GR {} {:x} {:x} {:x} {:?} {} {:?} {:?}", st.frame_count,st.bound_textures[0],mem.read_u32(0x004A_1B78).unwrap_or(0),st.active_pixel_shader,resolved_tex.map(|t|(t.width,t.height,t.format)),vertex_count,(rs_key.blend_enabled,rs_key.src_blend,rs_key.dst_blend),vbytes.chunks_exact(24).take(4).map(|v| (std::array::from_fn::<_,4,_>(|i|f32::from_le_bytes(v[i*4..][..4].try_into().unwrap())),format!("{:08x}",u32::from_le_bytes(v[16..20].try_into().unwrap())))).collect::<Vec<_>>()); }
                        let verts: Vec<Im2dVertex> = vbytes
                            .chunks_exact(24)
                            .map(|v| {
                                let x = f32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                                let y = f32::from_le_bytes([v[4], v[5], v[6], v[7]]);
                                let u_raw = f32::from_le_bytes([v[8], v[9], v[10], v[11]]);
                                let v_raw = f32::from_le_bytes([v[12], v[13], v[14], v[15]]);
                                let color = u32::from_le_bytes([v[16], v[17], v[18], v[19]]);
                                let (u, v_coord) = if has_tex {
                                    let un = if u_raw.abs() > 1.5 {
                                        u_raw / tex_wh.0
                                    } else {
                                        u_raw
                                    };
                                    let vn = if v_raw.abs() > 1.5 {
                                        v_raw / tex_wh.1
                                    } else {
                                        v_raw
                                    };
                                    (un, vn)
                                } else {
                                    (0.0, 0.0)
                                };
                                Im2dVertex {
                                    x,
                                    y,
                                    z: 0.0,
                                    rhw: 1.0,
                                    color,
                                    u,
                                    v: v_coord,
                                }
                            })
                            .collect();
                        rs_key.cull = CullMode::None;
                        rs_key.depth_test = false;
                        rs_key.depth_write = false;
                        if has_tex {
                            rs_key.blend_enabled = true;
                            rs_key.src_blend = BlendFactor::SrcAlpha;
                            rs_key.dst_blend = BlendFactor::OneMinusSrcAlpha;
                        }
                        bridge.submit_im2d(&mut *gpu, prim, &verts, None, bound_tex, &rs_key);
                    } else {
                        let layout = declared
                            .unwrap_or_else(|| vertex_layout(mem, st.active_vertex_shader, stride));
                        let material =
                            prepare_shaders(mem, &mut st, &layout, &mut bridge, &mut *gpu);
                        bridge.submit_material(
                            &mut *gpu,
                            prim,
                            &vbytes,
                            layout,
                            None,
                            vertex_count,
                            material,
                            &rs_key,
                        );
                    }
                }

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 16 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_DrawIndexedVerticesUP",
            Arc::new(move |cpu, mem, _| {
                // (PrimitiveType, MinVertexIndex, NumVertices, IndexCount, pIndexData, IndexDataFormat, pVertexStreamZeroData, VertexStreamZeroStride)
                let prim_type = read_stack_arg(cpu, mem, 0)?;
                let num_vertices = read_stack_arg(cpu, mem, 2)?;
                let index_count = read_stack_arg(cpu, mem, 3)?;
                let p_index_data = read_stack_arg(cpu, mem, 4)?;
                let index_format = read_stack_arg(cpu, mem, 5)?;
                let vb_ptr = read_stack_arg(cpu, mem, 6)?;
                let stride = read_stack_arg(cpu, mem, 7)?;

                flush_pending_guest_pushbuffer(mem, &c)?;

                if num_vertices > 0 && index_count > 0 && p_index_data != 0 && vb_ptr != 0 && stride > 0
                {
                    let indices = read_u16_indices(mem, p_index_data, index_count, index_format)?;
                    let byte_len = num_vertices.saturating_mul(stride) as usize;
                    let mut vbytes = vec![0u8; byte_len];
                    mem.read_bytes(vb_ptr, &mut vbytes)?;

                    let mut st = c.state.lock().unwrap();
                    let prim = d3d_primitive_to_xbox(prim_type);
                    let layout = vertex_layout(mem, st.active_vertex_shader, stride);
                    let rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                    let mut bridge = c.bridge.lock().unwrap();
                    let mut gpu = c.gpu.lock().unwrap();
                    let material = prepare_shaders(mem, &mut st, &layout, &mut bridge, &mut *gpu);
                    bridge.submit_material(
                        &mut *gpu,
                        prim,
                        &vbytes,
                        layout,
                        Some(&indices),
                        num_vertices,
                        material,
                        &rs_key,
                    );
                }

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 32 }, S_OK)?;
                Ok(())
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_indexed_subsets_keeps_strip_degenerates_and_full_u16_span() {
        let mut tail = [65534, 65532, 65532, 65535, 65533];
        assert_eq!(rebase_indices(&mut tail), (65532, 4));
        assert_eq!(tail, [2, 0, 0, 3, 1]);
        let mut full = [0, 65535, 0];
        assert_eq!(rebase_indices(&mut full), (0, 65536));
        assert_eq!(full, [0, 65535, 0]);
        assert_eq!(rebase_indices(&mut []), (0, 0));
    }

    #[test]
    fn race_filter_scales_linear_texels_but_keeps_normalized_mask_uvs() {
        let mem = GuestMemory::new();
        let mut st = crate::D3d8HleState::new();
        let linear = 0x0020_0000;
        let mask = linear + 0x100;
        for (address, fmt, size) in [(linear, 0x0001_1129, 0x090e_f13f), (mask, 0x0661_0f29, 0)] {
            mem.write_u32(address, 0x0004_0001).unwrap();
            mem.write_u32(address + 4, address + 0x400).unwrap();
            mem.write_u32(address + 12, fmt).unwrap();
            mem.write_u32(address + 16, size).unwrap();
        }
        st.bound_textures = [linear, linear, linear, mask];
        let bridge = GpuBridge::new(640, 480);
        let mut vertex = [
            640f32, 240., 0.5, 0.5, 0., 320., 240., 160., 0., 80., 120., 0.25, 0.75,
        ]
        .map(f32::to_le_bytes);
        vertex[4] = 0x80ff_0011u32.to_le_bytes();
        prepare_screen_vertices(&mem, &st, &bridge, vertex.as_flattened_mut());
        assert_eq!(vertex[4], 0x80ff_0011u32.to_le_bytes());
        let value = vertex.map(f32::from_le_bytes);
        assert_eq!(&value[..4], &[2., 0., 1., 2.]);
        assert_eq!(&value[5..], &[1., 1., 0.5, 0., 0.25, 0.5, 0.25, 0.75]);
    }

    #[test]
    fn draw_dump_filters_passes_without_renumbering_draws() {
        let mut main = crate::D3d8HleState::new();
        main.render_target_va = 0x004D_6A00;
        let mut cube = crate::D3d8HleState::new();
        cube.render_target_va = 0x0102_2C00;
        let mut exact = DrawDump::parse("1:draw.txt").unwrap();
        assert_eq!(exact.select(&main, true), None);
        assert_eq!(exact.select(&cube, true), Some((1, "draw.txt".into())));
        assert_eq!(exact.select(&main, true), None);

        let mut filtered = DrawDump::parse("1@0x004D6A00:scene:draw.txt").unwrap();
        assert_eq!(filtered.select(&main, true), None);
        assert_eq!(filtered.select(&cube, true), None);
        assert_eq!(filtered.select(&main, false), None);
        assert_eq!(
            filtered.select(&main, true),
            Some((3, "scene:draw.txt".into()))
        );
        assert_eq!(filtered.select(&main, true), None);
        assert!(DrawDump::parse("1@oops:draw.txt").is_none());
        assert!(DrawDump::parse("1@0@0@0:test").is_none());

        let mut car = DrawDump::parse("f2090@4D6A00@0x0101DCC1:car.txt").unwrap();
        main.frame_count = 2088;
        main.active_vertex_shader = 0x0101_DCC1;
        assert_eq!(car.select(&main, true), None);
        main.frame_count += 1;
        main.active_vertex_shader = 0x0101_EAD1;
        assert_eq!(car.select(&main, true), None);
        main.active_vertex_shader = 0x0101_DCC1;
        assert_eq!(car.select(&main, true), Some((2, "car.txt".into())));
    }

    #[test]
    fn damage_stream_interleaves_the_same_base_vertex_and_preserves_weight_order() {
        let mem = GuestMemory::new();
        let mut st = crate::D3d8HleState::new();
        let vs = 0x0020_0000;
        st.active_vertex_shader = vs | 1;
        let vb = vs + 0x200;
        let data = vs + 0x400;
        mem.write_u32(vb, 1).unwrap();
        mem.write_u32(vb + 4, data).unwrap();
        st.vertex_streams[1] = (vb, 8);
        for (slot, stream, offset, ty) in [
            (0, 0, 0, 0x32),
            (2, 0, 12, 0x16),
            (4, 1, 0, 0x25),
            (5, 1, 4, 0x44),
            (9, 0, 16, 0x22),
        ] {
            let decl = vs + 0x10 + slot * 16;
            mem.write_u32(decl + 4, stream).unwrap();
            mem.write_u32(decl + 8, offset).unwrap();
            mem.write_u32(decl + 12, ty).unwrap();
        }
        mem.write_u32(data + 8, 0x000f_0000).unwrap();
        mem.write_u32(data + 12, 0x0005_00fa).unwrap();
        mem.write_u32(data + 16, 0x0009_0003).unwrap();
        mem.write_u32(data + 20, 0x0000_807f).unwrap();
        let mut bytes = vec![0x88; 48];
        let layout = mesh_layout(&mem, &st, 24, 1, &mut bytes);
        assert_eq!(layout.stride, 32);
        assert_eq!(bytes.len(), 64);
        assert_eq!(&bytes[24..32], &[0, 0, 15, 0, 250, 0, 5, 0]);
        assert_eq!(&bytes[32..56], &[0x88; 24]);
        assert_eq!(&bytes[56..64], &[3, 0, 9, 0, 127, 128, 0, 0]);
        assert_eq!(layout.attributes[3].location, 7);
        assert_eq!(layout.attributes[4].location, 8);
        st.vertex_streams[1] = (0, 0);
        assert_eq!(mesh_layout(&mem, &st, 24, 1, &mut bytes).stride, 24);
    }

    #[test]
    fn stage_sampler_and_guest_mip_count_use_the_xdk_fields() {
        let mem = GuestMemory::new();
        let tex = 0x0020_0100;
        mem.write_u32(tex, 0x40001).unwrap();
        mem.write_u32(tex + 4, tex + 0x80).unwrap();
        mem.write_u32(tex + 12, 0x0678_0c29).unwrap();
        let view = resolve_guest_d3d_texture(&mem, tex).unwrap();
        assert_eq!((view.width, view.height, view.levels), (128, 64, 8));
        assert_eq!(view.byte_len(), 5480);
        let mut tss = [0; 32];
        tss[..9].copy_from_slice(&[1, 2, 3, 3, 3, 2, (-2.0f32).to_bits(), 0, 4]);
        let state = sampler(&tss);
        assert_eq!(
            state.address,
            [AddressMode::Repeat, AddressMode::Mirror, AddressMode::Clamp]
        );
        assert_eq!(state.max_anisotropy, 4);
        assert_eq!(state.mip_filter, MipFilter::Linear);
        assert_eq!(f32::from_bits(state.lod_bias_bits), -2.0);
    }

    #[test]
    fn vertex_stream_lookup_distinguishes_xdk_locks_and_packed_meshes() {
        let mem = GuestMemory::new();
        let mut st = crate::D3d8HleState::new();
        let vb = 0x0106_5240;
        let data = 0x0363_5000;
        mem.write_u32(vb + 4, data).unwrap();
        mem.write_u32(vb, 0x0100_0001).unwrap();
        assert_eq!(
            vertex_stream_data(&mem, &st, vb).unwrap(),
            data | 0x8000_0000
        );
        mem.write_u32(vb, 1).unwrap();
        assert_eq!(vertex_stream_data(&mem, &st, vb).unwrap(), data);
        mem.write_u32(vb, 0x0100_0001).unwrap();
        st.resources.insert(
            vb,
            crate::D3dResourceInfo {
                va: vb,
                data_va: 0x7090_0000,
                byte_len: 8192,
                width: 0,
                height: 0,
                format: 0,
                ref_count: 1,
            },
        );
        assert_eq!(vertex_stream_data(&mem, &st, vb).unwrap(), 0x7090_0000);
    }

    #[test]
    fn programmable_layout_uses_declared_offsets_and_types_instead_of_handle_bits() {
        use b3_runtime::PagePerm;
        let mem = GuestMemory::new();
        let vs = 0x0101_DCC0;
        mem.set_permissions(vs & !4095, 4096, PagePerm::READ | PagePerm::WRITE);
        let set = |slot: u32, offset: u32, format: u32| {
            let addr = vs + 0x10 + slot * 16;
            mem.write_u32(addr + 8, offset).unwrap();
            mem.write_u32(addr + 12, format).unwrap();
        };
        let attrs = |stride| {
            vertex_layout(&mem, vs | 1, stride)
                .attributes
                .into_iter()
                .map(|a| (a.location, a.offset, a.format))
                .collect::<Vec<_>>()
        };
        use VertexFormat::{Float2, Float3, Unorm8x4};
        // A 24-byte car and a 24-byte sky quad do not share a declaration.
        set(0, 0, 0x32);
        set(2, 12, 0x16);
        set(9, 16, 0x22);
        assert_eq!(
            attrs(24),
            [(0, 0, Float3), (1, 12, VertexFormat::Uint), (3, 16, Float2)]
        );
        set(2, 0, 2);
        set(3, 12, 0x40);
        set(10, 24, 0x22);
        assert_eq!(
            attrs(24),
            [(0, 0, Float3), (2, 12, Unorm8x4), (3, 16, Float2)]
        );
        assert_eq!(attrs(32)[3], (4, 24, Float2));

        set(0, 0, 0x42);
        set(3, 16, 0x40);
        set(9, 20, 0x22);
        set(10, 28, 0x22);
        assert_eq!(
            attrs(32),
            [
                (0, 0, VertexFormat::Float4),
                (2, 16, Unorm8x4),
                (3, 20, Float2)
            ]
        );
        assert_eq!(attrs(48)[3], (4, 28, Float2));
        set(0, 0, 0x32);
        set(10, 0, 2);
        assert_eq!(
            attrs(28),
            [(0, 0, Float3), (2, 16, Unorm8x4), (3, 20, Float2)]
        );
        set(3, 0, 2);
        set(9, 12, 0x22);
        assert_eq!(attrs(20), [(0, 0, Float3), (3, 12, Float2)]);
        // Invalid offsets and attributes on other streams cannot escape the bound stride.
        set(9, u32::MAX, 0x22);
        assert_eq!(attrs(20), [(0, 0, Float3)]);
        set(9, 12, 0x22);
        mem.write_u32(vs + 0xA0, 1).unwrap();
        assert_eq!(attrs(20), [(0, 0, Float3), (3, 12, Float2)]);
        mem.write_u32(vs + 0xA4, 1).unwrap();
        assert_eq!(attrs(20), [(0, 0, Float3)]);
        // Im2D declares float2 positions, so a 24-byte UI stream stays on its own path.
        set(0, 0, 0x22);
        assert!(shader_layout(&mem, vs | 1, 24).is_none());
        assert!(shader_layout(&mem, u32::MAX, 24).is_none());
        assert!(shader_layout(&mem, 0x0142, 24).is_none());
    }

    #[test]
    fn vertex_layout_from_fvf_maps_position_normal_color_uv() {
        // D3DFVF_XYZ (0x02) | D3DFVF_NORMAL (0x10) | D3DFVF_DIFFUSE (0x40) | D3DFVF_TEX1 (0x100)
        let layout = vertex_layout_from_fvf(0x0152, 36);
        assert_eq!(layout.stride, 36);
        assert_eq!(layout.attributes.len(), 4);
        assert_eq!((layout.attributes[0].location, layout.attributes[0].offset, layout.attributes[0].format), (0, 0, VertexFormat::Float3));
        assert_eq!((layout.attributes[1].location, layout.attributes[1].offset, layout.attributes[1].format), (1, 12, VertexFormat::Float3));
        assert_eq!((layout.attributes[2].location, layout.attributes[2].offset, layout.attributes[2].format), (2, 24, VertexFormat::Unorm8x4));
        assert_eq!((layout.attributes[3].location, layout.attributes[3].offset, layout.attributes[3].format), (3, 28, VertexFormat::Float2));
    }

    #[test]
    fn fixed_vertex_uniforms_packs_208_bytes_with_mvp() {
        let mut st = crate::D3d8HleState::new();
        // Translate world by (3, 4, 5) in row-major D3D layout (row 3).
        st.transforms[2][12] = 3.0;
        st.transforms[2][13] = 4.0;
        st.transforms[2][14] = 5.0;
        let bytes = crate::pushbuffer::build_fixed_vertex_uniforms(&st);
        assert_eq!(bytes.len(), 208);
        // WGSL column-major puts translation in col 3 (floats 12, 13, 14).
        let read_f32 = |idx: usize| {
            f32::from_le_bytes(bytes[idx * 4..idx * 4 + 4].try_into().unwrap())
        };
        assert!((read_f32(12) - 3.0).abs() < 1e-5);
        assert!((read_f32(13) - 4.0).abs() < 1e-5);
        assert!((read_f32(14) - 5.0).abs() < 1e-5);
    }
}
