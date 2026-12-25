//! Xbox D3D8 NV097 / NV2A pushbuffer ring consumer and `BeginPush`/`EndPush` shims.

use std::fmt;
use std::sync::Arc;

use b3_gpu_bridge::combiners::{CombinerState, build_fragment_wgsl};
use b3_gpu_bridge::encoder::{GpuBridge, RenderStateKey, XboxPrimitiveType};
use b3_gpu_bridge::fixed_func::{FixedFuncVertexKey, build_fixed_vertex_wgsl};
use b3_platform::gpu::{
    BlendFactor, CompareOp, CullMode, GpuDevice, PrimitiveTopology, VertexAttribute, VertexFormat,
    VertexLayout,
};
use b3_runtime::{Abi, DispatchTable, ExecTrap, GuestMemory, read_stack_arg, return_with_abi};

use crate::D3d8Context;
use crate::D3d8HleState;
use crate::device::D3DDEVICE_PUSH_OFFSET;

const S_OK: u32 = 0;

/// NV097 no-operation method.
pub const NV097_NO_OPERATION: u32 = 0x0100;
/// Color address within the current render target layout.
const NV097_SET_SURFACE_COLOR_OFFSET: u32 = 0x0210;
/// Pairs of 32-bit floating point vertex components, one pair per input.
const NV097_SET_VERTEX_DATA2F_M: u32 = 0x1880;
/// NV097 begin/end primitive assembly method (`0 = END`, `1..=9 = primitive type`).
pub const NV097_SET_BEGIN_END: u32 = 0x17FC;
/// NV097 inline vertex array data sink.
pub const NV097_INLINE_ARRAY: u32 = 0x1818;

/// Method header bit marking a non-increasing (constant target method) packet.
const NV_METHOD_NON_INCREASING: u32 = 0x4000_0000;
/// Mask selecting the header opcode bits `[31:29]`.
const NV_METHOD_TYPE_MASK: u32 = 0xE000_0000;
/// Shift for the DWORD count field in an NV2A method header.
const NV_METHOD_COUNT_SHIFT: u32 = 18;
/// Mask for the 11-bit DWORD count field.
const NV_METHOD_COUNT_MASK: u32 = 0x7FF;
/// Mask for the byte-aligned NV097 method offset.
const NV_METHOD_OFFSET_MASK: u32 = 0x1FFC;

/// Error returned when an NV097 pushbuffer stream is malformed or truncated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushbufferError(pub String);

impl fmt::Display for PushbufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PushbufferError {}

/// Maps an Xbox D3D8 / NV097 primitive type value (`1..=9`) to [`XboxPrimitiveType`].
pub(crate) fn d3d_primitive_to_xbox(prim: u32) -> XboxPrimitiveType {
    match prim {
        1 => XboxPrimitiveType::PointList,
        2 => XboxPrimitiveType::LineList,
        3 => XboxPrimitiveType::LineLoop,
        4 => XboxPrimitiveType::LineStrip,
        5 => XboxPrimitiveType::TriangleList,
        6 => XboxPrimitiveType::TriangleStrip,
        7 => XboxPrimitiveType::TriangleFan,
        8 => XboxPrimitiveType::QuadList,
        9 => XboxPrimitiveType::QuadStrip,
        _ => XboxPrimitiveType::TriangleList,
    }
}

fn map_cull_mode(val: u32) -> CullMode {
    match val {
        2 => CullMode::Front,
        3 => CullMode::Back,
        _ => CullMode::None,
    }
}

fn map_compare_op(val: u32) -> CompareOp {
    match val {
        1 => CompareOp::Never,
        2 => CompareOp::Less,
        3 => CompareOp::Equal,
        4 => CompareOp::LessEqual,
        5 => CompareOp::Greater,
        6 => CompareOp::NotEqual,
        7 => CompareOp::GreaterEqual,
        8 => CompareOp::Always,
        _ => CompareOp::LessEqual,
    }
}

fn map_blend_factor(val: u32) -> BlendFactor {
    match val {
        0 => BlendFactor::Zero,
        1 => BlendFactor::One,
        0x0300 => BlendFactor::SrcColor,
        0x0301 => BlendFactor::OneMinusSrcColor,
        0x0302 => BlendFactor::SrcAlpha,
        0x0303 => BlendFactor::OneMinusSrcAlpha,
        0x0304 => BlendFactor::DstAlpha,
        0x0305 => BlendFactor::OneMinusDstAlpha,
        0x0306 => BlendFactor::DstColor,
        0x0307 => BlendFactor::OneMinusDstColor,
        _ => BlendFactor::One,
    }
}

/// Builds a [`RenderStateKey`] from the current Xbox D3D8 render-state table.
pub(crate) fn build_render_state_key(
    state: &D3d8HleState,
    topology: PrimitiveTopology,
) -> RenderStateKey {
    let rs = &state.render_states;
    // XDK 5849 simple states use NV097 values. The method table at 0x003A8190
    // maps 0x39 to SET_DEPTH_FUNC, 0x3B to SET_BLEND_ENABLE and 0x40 to
    // SET_DEPTH_MASK. Slot 0x8F is the separate ZENABLE setter.
    if (0x0200..=0x0207).contains(&rs[0x39]) {
        return RenderStateKey {
            cull: CullMode::None,
            depth_test: rs[0x8F] != 0,
            depth_write: rs[0x40] != 0,
            depth_op: map_compare_op(rs[0x39] - 0x0200 + 1),
            blend_enabled: rs[0x3B] != 0,
            src_blend: map_blend_factor(rs[0x3E]),
            dst_blend: map_blend_factor(rs[0x3F]),
            topology,
        };
    }
    RenderStateKey {
        cull: map_cull_mode(rs[22]),
        depth_test: rs[7] != 0,
        depth_write: rs[14] != 0,
        depth_op: map_compare_op(rs[23]),
        blend_enabled: rs[27] != 0,
        src_blend: map_blend_factor(rs[19]),
        dst_blend: map_blend_factor(rs[20]),
        topology,
    }
}

/// Multiplies two row-major 4x4 matrices (`a * b`).
fn mat4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for r in 0..4 {
        for c in 0..4 {
            out[r * 4 + c] = a[r * 4] * b[c]
                + a[r * 4 + 1] * b[4 + c]
                + a[r * 4 + 2] * b[8 + c]
                + a[r * 4 + 3] * b[12 + c];
        }
    }
    out
}

fn mat4_transpose(m: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for r in 0..4 {
        for c in 0..4 {
            out[c * 4 + r] = m[r * 4 + c];
        }
    }
    out
}

/// The retail XDK shadow stores one dot-product row per constant. WGSL expects
/// columns, so transpose once on upload. World-space translations and sky scales
/// can both be much larger than the dimensions of the garage.
fn read_constant_matrix(mem: &GuestMemory, first: u32) -> Option<[f32; 16]> {
    const VS_CONSTANTS: u32 = 0x0035_FDF8;
    let base = VS_CONSTANTS + first * 16;
    let mut rows = [0.0; 16];
    for (i, value) in rows.iter_mut().enumerate() {
        *value = mem.read_f32(base + i as u32 * 4).ok()?;
        if !value.is_finite() {
            return None;
        }
    }
    rows.iter()
        .any(|&v| v != 0.0)
        .then(|| mat4_transpose(&rows))
}

/// The retail world and car shaders both dot v0 directly against c[112..115].
/// The game precomposes the object's transform for local-space draws. c[116..119]
/// is separate world data and can still belong to the last wheel on a scenery draw.
pub(crate) fn build_fixed_vertex_uniforms_with_mem(
    state: &D3d8HleState,
    mem: &GuestMemory,
) -> Vec<u8> {
    if state.active_vertex_shader & 1 != 0
        && let Some(wvp) = read_constant_matrix(mem, 112)
    {
        let world = read_constant_matrix(mem, 116).unwrap_or(state.transforms[2]);
        return pack_fixed_vertex_uniforms(state, wvp, world);
    }
    build_fixed_vertex_uniforms(state)
}

/// Builds the 208-byte uniform buffer matching `b3_gpu_bridge::fixed_func::FixedVertexUniforms`.
///
/// Row-major D3D matrices (`v_row * M`) have the exact same memory layout as column-major
/// WGSL matrices (`M_col * v_col`), with translation at float indices `12, 13, 14`.
pub(crate) fn build_fixed_vertex_uniforms(state: &D3d8HleState) -> Vec<u8> {
    // D3D8 transform indices: 0 = View, 1 = Projection, 2/3 = World.
    let view = &state.transforms[0];
    let proj = &state.transforms[1];
    let world = &state.transforms[2];
    let wv = mat4_mul(world, view);
    let wvp = mat4_mul(&wv, proj);
    pack_fixed_vertex_uniforms(state, wvp, *world)
}

fn pack_fixed_vertex_uniforms(state: &D3d8HleState, wvp: [f32; 16], world: [f32; 16]) -> Vec<u8> {
    let inv_w = if state.viewport[2] > 1.0 {
        2.0 / state.viewport[2]
    } else {
        2.0 / 640.0
    };
    let inv_h = if state.viewport[3] > 1.0 {
        2.0 / state.viewport[3]
    } else {
        2.0 / 480.0
    };

    let mut out = Vec::with_capacity(208);
    for f in wvp {
        out.extend_from_slice(&f.to_le_bytes());
    }
    for f in world {
        out.extend_from_slice(&f.to_le_bytes());
    }
    // viewport_inv
    for f in [inv_w, inv_h, 0.0f32, 0.0f32] {
        out.extend_from_slice(&f.to_le_bytes());
    }
    // light_dir (default directional key light)
    for f in [0.0f32, 1.0f32, -0.5f32, 0.0f32] {
        out.extend_from_slice(&f.to_le_bytes());
    }
    // light_diffuse
    for f in [0.85f32, 0.85f32, 0.85f32, 1.0f32] {
        out.extend_from_slice(&f.to_le_bytes());
    }
    // light_ambient
    for f in [0.35f32, 0.35f32, 0.35f32, 1.0f32] {
        out.extend_from_slice(&f.to_le_bytes());
    }
    // fog_params (start, end, density, unused)
    for f in [0.0f32, 1000.0f32, 0.0f32, 0.0f32] {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

/// Generates a vertex shader WGSL source from the active programmable VS or a fixed-function key
/// derived strictly from `layout.attributes` so the WGSL `VertexInput` always matches the
/// bound vertex descriptor.
pub(crate) fn default_vs_wgsl(state: &D3d8HleState, layout: &VertexLayout) -> String {
    let vs = state.active_vertex_shader;
    if (vs & 1) != 0
        && let Some(wgsl) = state.vertex_shaders.get(&vs)
    {
        return wgsl.clone();
    }
    let has_normal = layout
        .attributes
        .iter()
        .any(|a| a.location == 1 && a.format == VertexFormat::Float3);
    let has_color = layout.attributes.iter().any(|a| a.location == 2);
    let num_uv_sets = layout
        .attributes
        .iter()
        .filter(|a| (3..=6).contains(&a.location))
        .count()
        .min(4) as u8;
    let lit = has_normal && state.render_states[137] != 0; // D3DRS_LIGHTING (desktop fallback)
    build_fixed_vertex_wgsl(&FixedFuncVertexKey {
        pre_transformed_2d: false,
        has_color,
        num_uv_sets,
        lit,
        fog_enabled: false,
    })
}

/// Generates a fragment shader WGSL source from the active programmable PS or bound texture stages.
pub(crate) fn default_fs_wgsl(state: &D3d8HleState) -> String {
    let ps = state.active_pixel_shader;
    if ps != 0
        && let Some(wgsl) = state.pixel_shaders.get(&ps)
    {
        return wgsl.clone();
    }
    const fn pack_icw(a: u8, b: u8, c: u8, d: u8) -> u32 {
        ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | (d as u32)
    }
    const fn pack_ocw(cd_dst: u32, ab_dst: u32, sum_dst: u32) -> u32 {
        (cd_dst & 0xF) | ((ab_dst & 0xF) << 4) | ((sum_dst & 0xF) << 8)
    }
    let mut bound_mask = 0u8;
    for (stage, &tex_va) in state.bound_textures.iter().enumerate() {
        if tex_va != 0 {
            bound_mask |= 1u8 << stage;
        }
    }
    if (bound_mask & 1) != 0 {
        let mut stages: [b3_gpu_bridge::combiners::CombinerStage; 8] =
            std::array::from_fn(|_| b3_gpu_bridge::combiners::CombinerStage::default());
        // Stage 0: r0 = t0 * 1.0 (avoid crushing brightness when vertex diffuse is dark AO/baked).
        stages[0] = b3_gpu_bridge::combiners::CombinerStage {
            rgb_icw: pack_icw(0x08, 0x20, 0x00, 0x00), // t0 * UNSIGNED_INVERT(0)
            alpha_icw: pack_icw(0x08, 0x20, 0x00, 0x00),
            rgb_ocw: pack_ocw(0x0, 0xC, 0x0),
            alpha_ocw: pack_ocw(0x0, 0xC, 0x0),
        };
        build_fragment_wgsl(&CombinerState {
            num_stages: 1,
            stages,
            final_cw0: pack_icw(0x00, 0x00, 0x0C, 0x00),
            final_cw1: pack_icw(0x00, 0x00, 0x0C, 0x00),
            bound_textures: bound_mask,
            ..CombinerState::default()
        })
    } else {
        // Untextured fallback: output vertex diffuse color v0.
        build_fragment_wgsl(&CombinerState {
            num_stages: 0,
            final_cw0: pack_icw(0x00, 0x00, 0x04, 0x00),
            final_cw1: pack_icw(0x00, 0x00, 0x04, 0x00),
            bound_textures: bound_mask,
            ..CombinerState::default()
        })
    }
}

fn infer_inline_vertex_words(state: &D3d8HleState, prim: XboxPrimitiveType, total: usize) -> usize {
    let stream_stride = state.vertex_streams[0].1 as usize;
    if stream_stride >= 12 && stream_stride % 4 == 0 {
        let wpv = stream_stride / 4;
        if total % wpv == 0 {
            return wpv;
        }
    }
    match prim {
        XboxPrimitiveType::QuadList => {
            if total == 16 {
                4
            } else if total % 3 == 0 {
                3
            } else if total % 4 == 0 {
                4
            } else {
                3
            }
        }
        _ => {
            if total % 3 == 0 {
                3
            } else if total % 4 == 0 {
                4
            } else {
                3
            }
        }
    }
}

fn flush_inline_array(
    prim: XboxPrimitiveType,
    inline_words: &[u32],
    state: &D3d8HleState,
    bridge: &mut GpuBridge,
    gpu: &mut dyn GpuDevice,
) {
    if inline_words.is_empty() {
        return;
    }
    let words_per_vertex = infer_inline_vertex_words(state, prim, inline_words.len());
    let vertex_count = (inline_words.len() / words_per_vertex) as u32;
    if vertex_count == 0 {
        return;
    }

    let stride = (words_per_vertex * 4) as u32;
    let layout = VertexLayout {
        stride,
        attributes: vec![VertexAttribute {
            location: 0,
            offset: 0,
            format: if words_per_vertex >= 4 {
                VertexFormat::Float4
            } else {
                VertexFormat::Float3
            },
        }],
    };

    let used_words = (vertex_count as usize) * words_per_vertex;
    let mut vertex_bytes = Vec::with_capacity(used_words * 4);
    for &word in &inline_words[..used_words] {
        vertex_bytes.extend_from_slice(&word.to_le_bytes());
    }

    let vs_wgsl = default_vs_wgsl(state, &layout);
    let fs_wgsl = default_fs_wgsl(state);
    let rs_key = build_render_state_key(state, PrimitiveTopology::TriangleList);
    bridge.submit_3d_batch(
        gpu,
        prim,
        &vertex_bytes,
        layout,
        None,
        vertex_count,
        &[],
        &[],
        &vs_wgsl,
        &fs_wgsl,
        &rs_key,
    );
}

/// Parses and executes a slice of NV097 / NV2A pushbuffer DWORDs.
///
/// Supports both increasing method headers (`(count << 18) | method`) and
/// non-increasing method headers (`0x4000_0000 | (count << 18) | method`).
/// Handles `NV097_SET_BEGIN_END` (`0x17FC`) and `NV097_INLINE_ARRAY` (`0x1818`),
/// flushing accumulated inline vertices via [`GpuBridge::submit_3d_batch`] on `END`.
pub fn consume_nv097_pushbuffer_words(
    words: &[u32],
    state: &mut D3d8HleState,
    bridge: &mut GpuBridge,
    gpu: &mut dyn GpuDevice,
) -> Result<usize, PushbufferError> {
    consume_packets(words, state, bridge, gpu, None)
}

// Immediate draws also need the shader definitions and texture descriptors
// from the guest. The standalone packet decoder still accepts inline arrays.
fn consume_packets(
    words: &[u32],
    state: &mut D3d8HleState,
    bridge: &mut GpuBridge,
    gpu: &mut dyn GpuDevice,
    mem: Option<&GuestMemory>,
) -> Result<usize, PushbufferError> {
    let mut vertex = [[0.0; 2]; 5];
    let mut vertices = Vec::new();
    let mut idx = 0usize;
    let mut active_prim: Option<XboxPrimitiveType> = None;
    let mut inline_words: Vec<u32> = Vec::new();

    while idx < words.len() {
        let header = words[idx];
        idx += 1;

        // Zero words act as NOP padding inside the pushbuffer ring.
        if header == 0 {
            continue;
        }

        let header_type = header & NV_METHOD_TYPE_MASK;
        let non_increasing = match header_type {
            0x0000_0000 => false,
            NV_METHOD_NON_INCREASING => true,
            _ => {
                return Err(PushbufferError(format!(
                    "unsupported NV097 pushbuffer header {header:#010x} at word {}",
                    idx - 1
                )));
            }
        };

        let count = ((header >> NV_METHOD_COUNT_SHIFT) & NV_METHOD_COUNT_MASK) as usize;
        let base_method = header & NV_METHOD_OFFSET_MASK;

        if idx + count > words.len() {
            return Err(PushbufferError(format!(
                "truncated NV097 packet at word {}: need {count} words, have {}",
                idx - 1,
                words.len() - idx
            )));
        }

        for offset in 0..count {
            let value = words[idx + offset];
            let method = if non_increasing {
                base_method
            } else {
                base_method.wrapping_add((offset as u32) * 4)
            };

            match method {
                NV097_NO_OPERATION => {}
                NV097_SET_SURFACE_COLOR_OFFSET => bridge.set_color_offset(gpu, value),
                NV097_SET_BEGIN_END => {
                    if let Some(prim) = active_prim.take() {
                        flush_inline_array(prim, &inline_words, state, bridge, gpu);
                        if let Some(mem) = mem
                            && !vertices.is_empty()
                        {
                            crate::draw::draw_immediate(mem, state, bridge, gpu, prim, &vertices);
                        }
                    }
                    inline_words.clear();
                    vertices.clear();
                    if value != 0 {
                        active_prim = Some(d3d_primitive_to_xbox(value));
                    }
                }
                NV097_SET_VERTEX_DATA2F_M..=0x18FC if active_prim.is_some() => {
                    let word = ((method - NV097_SET_VERTEX_DATA2F_M) / 4) as usize;
                    let slot = match word / 2 {
                        0 => 0,
                        i @ 9..=12 => i - 8,
                        _ => continue,
                    };
                    vertex[slot][word % 2] = f32::from_bits(value);
                    if word == 1 {
                        vertices.push(vertex);
                    }
                }
                NV097_INLINE_ARRAY if active_prim.is_some() => inline_words.push(value),
                _ => {
                    // Unrecognized NV097 methods are consumed cleanly without trapping.
                }
            }
        }

        idx += count;
    }

    Ok(idx)
}

/// Flushes any unread pushbuffer DWORDs written by the guest between
/// `last_consumed_push_va` and the current `m_pPush` pointer in `D3DDevice`.
pub fn flush_pending_guest_pushbuffer(
    mem: &GuestMemory,
    ctx: &D3d8Context,
) -> Result<usize, ExecTrap> {
    let mut st = ctx.state.lock().unwrap();
    if st.p_device_va == 0 {
        return Ok(0);
    }

    let guest_push_va = mem.read_u32(st.p_device_va.wrapping_add(D3DDEVICE_PUSH_OFFSET))?;
    // The retail renderer clears m_pPush between passes. The lazy XDK setters
    // then restart the producer at m_pPushBase. Forget the previous packet
    // boundary even if the next batch grows beyond the old cursor in one go.
    if st.push_base_va != 0
        && (guest_push_va == 0
            || (st.push_base_va..st.last_consumed_push_va).contains(&guest_push_va))
    {
        st.last_consumed_push_va = st.push_base_va;
    }
    let last_va = st.last_consumed_push_va;
    if guest_push_va <= last_va {
        return Ok(0);
    }

    let effective_end = if st.push_limit_va != 0 && guest_push_va > st.push_limit_va {
        st.push_limit_va
    } else {
        guest_push_va
    };
    let byte_len = effective_end.saturating_sub(last_va) as usize;
    let word_count = byte_len / 4;
    if word_count == 0 {
        return Ok(0);
    }

    let mut raw = vec![0u8; word_count * 4];
    mem.read_bytes(last_va, &mut raw)?;
    let words: Vec<u32> = raw
        .chunks_exact(4)
        .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect();

    st.last_consumed_push_va = last_va.wrapping_add((word_count * 4) as u32);

    let mut bridge = ctx.bridge.lock().unwrap();
    let mut gpu = ctx.gpu.lock().unwrap();
    match consume_packets(&words, &mut st, &mut bridge, &mut *gpu, Some(mem)) {
        Ok(consumed) => Ok(consumed),
        Err(err) => {
            static WARNED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                eprintln!("d3d8::pushbuffer: skipping unrecognized stream at {last_va:#010X}: {}", err.0);
            }
            Ok(0)
        }
    }
}

/// Registers `D3DDevice_BeginPush` and `D3DDevice_EndPush` into `table`.
pub fn register(table: &mut DispatchTable, ctx: Arc<D3d8Context>) {
    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_BeginPush",
            Arc::new(move |cpu, mem, _| {
                // (Size) -> m_pPush
                let _size = read_stack_arg(cpu, mem, 0)?;
                let p_push = {
                    let st = c.state.lock().unwrap();
                    if st.p_device_va != 0 {
                        mem.read_u32(st.p_device_va.wrapping_add(D3DDEVICE_PUSH_OFFSET))?
                    } else {
                        st.last_consumed_push_va
                    }
                };
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, p_push)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_EndPush",
            Arc::new(move |cpu, mem, _| {
                // (pPush)
                let new_push_va = read_stack_arg(cpu, mem, 0)?;
                {
                    let st = c.state.lock().unwrap();
                    if st.p_device_va != 0 && new_push_va != 0 {
                        mem.write_u32(
                            st.p_device_va.wrapping_add(D3DDEVICE_PUSH_OFFSET),
                            new_push_va,
                        )?;
                    }
                }
                flush_pending_guest_pushbuffer(mem, &c)?;
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, S_OK)?;
                Ok(())
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use b3_platform::gpu::{
        BufferId, DrawCall, PipelineDesc, PipelineId, ShaderFormatCap, ShaderId, ShaderStage,
        TextureDesc, TextureId,
    };

    #[derive(Default)]
    struct RecordingGpu {
        next_id: u64,
        buffers: HashMap<BufferId, Vec<u8>>,
        draws: Vec<DrawCall>,
        target: Option<b3_platform::gpu::ColorTarget>,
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
            TextureId(self.alloc_id())
        }
        fn upload_texture_data(&mut self, _id: TextureId, _mip_level: u32, _data: &[u8]) {}
        fn destroy_texture(&mut self, _id: TextureId) {}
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
            ShaderId(self.alloc_id())
        }
        fn create_pipeline(&mut self, _desc: PipelineDesc) -> PipelineId {
            PipelineId(self.alloc_id())
        }
        fn set_render_target(&mut self, target: Option<b3_platform::gpu::ColorTarget>) {
            self.target = target;
        }
        fn clear_color(&mut self, _rgba: [f32; 4]) {}
        fn clear_depth_stencil(&mut self, _depth: f32, _stencil: u8) {}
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
        fn present(&mut self) {}
    }

    #[test]
    fn push_consumer_follows_cleared_and_rewound_device_cursors() {
        use std::sync::Mutex;
        let ctx = D3d8Context::new(Arc::new(Mutex::new(RecordingGpu::default())), 640, 480);
        let mem = GuestMemory::new();
        let dev = 0x7000_0000;
        let base = 0x7000_3000;
        {
            let mut st = ctx.state.lock().unwrap();
            st.p_device_va = dev;
            st.push_base_va = base;
            st.push_limit_va = base + 4096;
            st.last_consumed_push_va = base + 0x30;
        }
        let flush = |cursor| {
            mem.write_u32(dev, cursor).unwrap();
            flush_pending_guest_pushbuffer(&mem, &ctx).unwrap()
        };
        assert_eq!(flush(0), 0);
        // The old boundary at +0x30 now falls inside the 0x18E0 payload.
        mem.write_u32(base + 0x2C, 0x0008_18E0).unwrap();
        mem.write_u32(base + 0x30, 0.5f32.to_bits()).unwrap();
        mem.write_u32(base + 0x34, 0.5f32.to_bits()).unwrap();
        assert_eq!(flush(base + 0x38), 14);
        assert_eq!(flush(base + 0x38), 0);
        mem.write_u32(base, 0x0004_1710).unwrap();
        assert_eq!(flush(base + 8), 2);
        assert_eq!(flush(base + 8), 0);
        assert_eq!(ctx.state.lock().unwrap().last_consumed_push_va, base + 8);
    }

    #[test]
    fn immediate_screen_draw_targets_the_new_offset_and_uses_texel_coordinates() {
        use b3_gpu_bridge::encoder::GuestSurface;
        use b3_runtime::PagePerm;
        let mut st = D3d8HleState::new();
        let mut bridge = GpuBridge::new(640, 480);
        let mut gpu = RecordingGpu::default();
        let mem = GuestMemory::new();
        let vs = 0x0020_0000;
        let ps = vs + 0x300;
        let source = vs + 0x500;
        let first = GuestSurface::flat(0x100_0000, 160, 120);
        let second = GuestSurface::flat(0x110_0000, 160, 120);
        mem.set_permissions(vs, 4096, PagePerm::READ | PagePerm::WRITE);
        mem.set_permissions(0x0035_F000, 8192, PagePerm::READ | PagePerm::WRITE);
        mem.write_f32(0x0035_FDF8 + 112 * 16, 1.).unwrap();
        st.active_vertex_shader = vs | 1;
        st.active_pixel_shader = ps;
        st.bound_textures = [source; 4];
        // MOV oPos,v0. No CPU-readable storage exists behind the texture.
        for (addr, word) in [
            (vs + 8, 1),
            (vs + 12, 5),
            (vs + 0x114, 0x0010_0b00),
            (vs + 0x11c, 0x0020_001b),
            (vs + 0x120, 2 << 26),
            (vs + 0x124, 0xf801),
            (ps + 8, ps + 12),
            (ps + 12 + 0xd4, 1),
            (ps + 12 + 0xd8, 0x8421),
            (ps + 12 + 0x20, 0x800),
            (ps + 12 + 0x24, 0x1880),
            (source, 0x0005_0001),
            (source + 4, first.data),
            (source + 12, 0x0001_1129),
            (source + 16, 0x0407_709f),
        ] {
            mem.write_u32(addr, word).unwrap();
        }
        bridge.set_render_target(&mut gpu, Some((first, 0)));
        let mut words = vec![0x0004_0210, second.data, 0x0004_17fc, 5];
        for [x, y] in [[0f32, 0.], [320., 0.], [0., 240.]] {
            for stage in 0..4 {
                words.extend([0x0008_18c8 + 8 * stage, (x + 0.5).to_bits(), y.to_bits()]);
            }
            words.extend([0x0008_1880, x.to_bits(), y.to_bits()]);
        }
        words.extend([0x0004_17fc, 0]);
        consume_packets(&words, &mut st, &mut bridge, &mut gpu, Some(&mem)).unwrap();
        assert_eq!(bridge.sample_render_target(second), None);
        assert_eq!(gpu.draws.len(), 1);
        let draw = &gpu.draws[0];
        assert_eq!(draw.vertex_count, 3);
        assert_eq!(
            draw.textures,
            [bridge.sample_render_target(first).unwrap(); 4]
        );
        assert_ne!(draw.textures[0], gpu.target.unwrap().texture);
        assert_eq!(draw.uniform_bytes.len(), (192 + 22) * 16);
        let bytes = &gpu.buffers[&draw.vertex_buffer];
        let v: Vec<_> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect();
        assert_eq!(&v[..5], &[-1., 1., 0., 0.5 / 160., 0.]);
        assert_eq!(&v[11..14], &[3., 1., 0.]);
        assert_eq!(&v[22..25], &[-1., -3., 0.]);
        assert_eq!(&v[31..], &[0.5 / 160., 2.]);
    }

    #[test]
    fn parses_inline_nv097_begin_end_quad_pushbuffer_into_gpu_bridge_draw() {
        let mut state = D3d8HleState::new();
        let mut bridge = GpuBridge::new(640, 480);
        let mut gpu = RecordingGpu::default();

        // Build NV097 pushbuffer:
        // 1) Increasing header: BEGIN QUADS (8)
        // 2) Non-increasing header: 12 words (4 XYZ vertices) to NV097_INLINE_ARRAY (0x1818)
        // 3) Increasing header: END (0)
        let mut words = Vec::new();
        words.push((1u32 << NV_METHOD_COUNT_SHIFT) | NV097_SET_BEGIN_END);
        words.push(8); // QUADS

        let quad_verts: [[f32; 3]; 4] = [
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
        ];
        words.push(NV_METHOD_NON_INCREASING | (12u32 << NV_METHOD_COUNT_SHIFT) | NV097_INLINE_ARRAY);
        for v in &quad_verts {
            words.push(v[0].to_bits());
            words.push(v[1].to_bits());
            words.push(v[2].to_bits());
        }

        words.push((1u32 << NV_METHOD_COUNT_SHIFT) | NV097_SET_BEGIN_END);
        words.push(0); // END

        let consumed = consume_nv097_pushbuffer_words(&words, &mut state, &mut bridge, &mut gpu)
            .expect("pushbuffer parses cleanly");
        assert_eq!(consumed, words.len());
        assert_eq!(gpu.draws.len(), 1);
        assert_eq!(gpu.draws[0].vertex_count, 4);
        assert_eq!(gpu.draws[0].index_count, 6);
        assert!(gpu.draws[0].index_buffer.is_some());
    }

    fn write_constants(mem: &GuestMemory, first: u32, rows: [f32; 16]) {
        for (i, value) in rows.into_iter().enumerate() {
            let addr = 0x0035_FDF8 + first * 16 + i as u32 * 4;
            mem.write_u32(addr, value.to_bits()).unwrap();
        }
    }

    #[test]
    fn programmable_wvp_uses_the_four_dot_products_once_even_at_track_scale() {
        use b3_runtime::PagePerm;
        let mem = GuestMemory::new();
        mem.set_permissions(0x0036_0000, 4096, PagePerm::READ | PagePerm::WRITE);
        let mut st = D3d8HleState::new();
        st.active_vertex_shader = 0x0101_DCC1;
        st.transforms[2][12] = 9.0;
        write_constants(
            &mem,
            112,
            [
                2.0, 0.0, -1.0, -3730.0, 0.0, 3.0, -0.5, 6.0, 0.5, 0.0, 1.0, 4063.5, 0.5, 0.0, 1.0,
                4064.0,
            ],
        );
        write_constants(
            &mem,
            116,
            [
                1.0, 0.0, 0.0, 5141.0, 0.0, 1.0, 0.0, 149.0, 0.0, 0.0, 1.0, 1984.0, 0.0, 0.0, 0.0,
                1.0,
            ],
        );

        let bytes = build_fixed_vertex_uniforms_with_mem(&st, &mem);
        assert_eq!(bytes.len(), 208);
        let floats: [f32; 32] = std::array::from_fn(|i| {
            f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
        });
        assert_eq!(
            &floats[..16],
            &[
                2.0, 0.0, 0.5, 0.5, 0.0, 3.0, 0.0, 0.0, -1.0, -0.5, 1.0, 1.0, -3730.0, 6.0, 4063.5,
                4064.0,
            ]
        );
        assert_eq!(&floats[28..32], &[5141.0, 149.0, 1984.0, 1.0]);
        // Missing or stale object data must never displace the position again.
        write_constants(&mem, 116, [f32::INFINITY; 16]);
        let fallback = build_fixed_vertex_uniforms_with_mem(&st, &mem);
        assert_eq!(&fallback[..64], &bytes[..64]);
        assert_eq!(
            &fallback[64..128],
            &build_fixed_vertex_uniforms(&st)[64..128]
        );

        st.active_vertex_shader = 0x0142;
        assert_eq!(
            build_fixed_vertex_uniforms_with_mem(&st, &mem),
            build_fixed_vertex_uniforms(&st)
        );
    }

    #[test]
    fn invalid_wvp_preserves_the_fixed_function_camera() {
        use b3_runtime::PagePerm;
        let mem = GuestMemory::new();
        let mut st = D3d8HleState::new();
        st.active_vertex_shader = 1;
        st.transforms[0][13] = -2.75;
        st.transforms[1][0] = 2.414;
        let expected = build_fixed_vertex_uniforms(&st);
        mem.set_permissions(0x0036_0000, 4096, PagePerm::NONE);
        assert_eq!(build_fixed_vertex_uniforms_with_mem(&st, &mem), expected);
        mem.set_permissions(0x0036_0000, 4096, PagePerm::READ | PagePerm::WRITE);
        for rows in [[0.0; 16], [f32::NAN; 16], [f32::NEG_INFINITY; 16]] {
            write_constants(&mem, 112, rows);
            assert_eq!(build_fixed_vertex_uniforms_with_mem(&st, &mem), expected);
        }
    }

    #[test]
    fn xdk_depth_and_blend_states_distinguish_solid_geometry_and_shadows() {
        let mut st = D3d8HleState::new();
        st.render_states[0x39] = 0x0203;
        st.render_states[0x8F] = 1;
        st.render_states[0x40] = 1;
        let solid = build_render_state_key(&st, PrimitiveTopology::TriangleList);
        assert!(solid.depth_test && solid.depth_write && !solid.blend_enabled);
        assert_eq!(solid.depth_op, CompareOp::LessEqual);
        st.render_states[0x40] = 0;
        st.render_states[0x3B] = 1;
        st.render_states[0x3E] = 0x0302;
        st.render_states[0x3F] = 0x0303;
        let shadow = build_render_state_key(&st, PrimitiveTopology::TriangleList);
        assert!(shadow.depth_test && !shadow.depth_write && shadow.blend_enabled);
        assert_eq!(shadow.src_blend, BlendFactor::SrcAlpha);
        assert_eq!(shadow.dst_blend, BlendFactor::OneMinusSrcAlpha);
    }

    #[test]
    fn default_vs_wgsl_matches_layout_attributes_even_when_fvf_requests_color() {
        let mut state = D3d8HleState::new();
        // FVF advertises D3DFVF_DIFFUSE (0x40) | D3DFVF_TEX1 (0x100), but layout only has position.
        state.active_vertex_shader = 0x0142;
        let layout = VertexLayout {
            stride: 12,
            attributes: vec![VertexAttribute {
                location: 0,
                offset: 0,
                format: VertexFormat::Float3,
            }],
        };
        let wgsl = default_vs_wgsl(&state, &layout);
        assert!(!wgsl.contains("@location(2) color"));
        assert!(!wgsl.contains("@location(3) uv0"));
    }

    #[test]
    fn default_fs_wgsl_outputs_textured_or_vertex_color_not_black() {
        let mut state = D3d8HleState::new();
        let untex = default_fs_wgsl(&state);
        assert!(untex.contains("v0.rgb"), "untextured fallback must output v0");
        state.bound_textures[0] = 0x0100_0000;
        let tex = default_fs_wgsl(&state);
        assert!(tex.contains("t0.rgb"), "textured fallback must sample t0");
        assert!(tex.contains("r0.rgb"), "textured fallback must output r0");
    }
}
