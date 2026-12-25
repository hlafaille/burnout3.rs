//! Xbox D3D8 draw-call shims (`DrawVertices`, `DrawIndexedVertices`, `*UP`).

use std::sync::Arc;

use b3_gpu_bridge::encoder::Im2dVertex;
use b3_gpu_bridge::texture::XboxTexFormat;
use b3_platform::gpu::{
    BlendFactor, CullMode, PrimitiveTopology, TextureId, VertexAttribute, VertexFormat,
    VertexLayout,
};
use b3_runtime::{Abi, DispatchTable, GuestMemory, read_stack_arg, return_with_abi};

use crate::D3d8Context;
use crate::pushbuffer::{
    build_fixed_vertex_uniforms, build_render_state_key, d3d_primitive_to_xbox, default_fs_wgsl,
    default_vs_wgsl, flush_pending_guest_pushbuffer,
};

const S_OK: u32 = 0;
const D3DFMT_INDEX32: u32 = 102;

/// Builds a [`VertexLayout`] from the active Xbox D3D8 FVF handle and stream stride.
/// Matches `@location(0..=6)` in `b3_gpu_bridge::fixed_func`.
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

fn resolve_bound_textures(
    mem: &GuestMemory,
    st: &crate::D3d8HleState,
    bridge: &mut b3_gpu_bridge::encoder::GpuBridge,
    gpu: &mut dyn b3_platform::gpu::GpuDevice,
) -> Vec<TextureId> {
    let mut out = Vec::new();
    for stage in 0..4usize {
        let tex_va = st.bound_textures[stage];
        let Some((data_va, tw, th, xfmt, byte_len)) = resolve_guest_d3d_texture(mem, tex_va) else {
            continue;
        };
        let mut raw = vec![0u8; byte_len];
        if mem.read_bytes(data_va, &mut raw).is_err() {
            continue;
        }
        let palette_opt: Option<[[u8; 4]; 256]> = if xfmt == XboxTexFormat::P8 {
            let pal_va = st.bound_palettes[stage];
            let pal_data_va = if pal_va != 0 {
                mem.read_u32(pal_va.wrapping_add(4)).unwrap_or(0)
            } else {
                0
            };
            if pal_data_va != 0 {
                let mut pbuf = [0u8; 1024];
                if mem.read_bytes(pal_data_va, &mut pbuf).is_ok() {
                    let mut pal = [[0u8; 4]; 256];
                    for (i, slot) in pal.iter_mut().enumerate() {
                        let o = i * 4;
                        *slot = [pbuf[o], pbuf[o + 1], pbuf[o + 2], pbuf[o + 3]];
                    }
                    Some(pal)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Ok(tid) = bridge.upload_or_get_guest_texture(
            gpu,
            data_va,
            tw,
            th,
            xfmt,
            &raw,
            palette_opt.as_ref(),
        ) {
            out.push(tid);
        }
    }
    out
}

fn resolve_guest_d3d_texture(
    mem: &GuestMemory,
    tex_va: u32,
) -> Option<(u32, u32, u32, XboxTexFormat, usize)> {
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
    let (xfmt, byte_len) = match color_fmt {
        0x0C => (XboxTexFormat::Dxt1, ((width / 4).max(1) * (height / 4).max(1) * 8) as usize),
        0x0E => (XboxTexFormat::Dxt3, ((width / 4).max(1) * (height / 4).max(1) * 16) as usize),
        0x0F => (XboxTexFormat::Dxt5, ((width / 4).max(1) * (height / 4).max(1) * 16) as usize),
        0x06 => (XboxTexFormat::A8R8G8B8, (width * height * 4) as usize),
        0x07 => (XboxTexFormat::X8R8G8B8, (width * height * 4) as usize),
        0x05 => (XboxTexFormat::R5G6B5, (width * height * 2) as usize),
        0x02 => (XboxTexFormat::A1R5G5B5, (width * height * 2) as usize),
        0x04 => (XboxTexFormat::A4R4G4B4, (width * height * 2) as usize),
        0x0B => (XboxTexFormat::P8, (width * height) as usize),
        0x12 => (XboxTexFormat::LinearA8R8G8B8, (width * height * 4) as usize),
        0x24 => (XboxTexFormat::Yuy2, (width * height * 2) as usize),
        _ => return None,
    };
    Some((data_va, width, height, xfmt, byte_len))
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
                    let st = c.state.lock().unwrap();
                    let (vb_va, stride) = st.vertex_streams[0];
                    if vb_va != 0 && stride > 0 {
                        let data_va = st
                            .resources
                            .get(&vb_va)
                            .map(|info| info.data_va)
                            .unwrap_or(0);
                        let data_va = if data_va != 0 {
                            data_va
                        } else {
                            mem.read_u32(vb_va.wrapping_add(4))?
                        };
                        let start_byte = start_vertex.saturating_mul(stride);
                        let byte_len = vertex_count.saturating_mul(stride) as usize;
                        let mut vbytes = vec![0u8; byte_len];
                        mem.read_bytes(data_va.wrapping_add(start_byte), &mut vbytes)?;

                        let prim = d3d_primitive_to_xbox(prim_type);
                        let vs_wgsl = default_vs_wgsl(&st);
                        let fs_wgsl = default_fs_wgsl(&st);
                        let uniforms = build_fixed_vertex_uniforms(&st);
                        let layout = vertex_layout_from_fvf(st.active_vertex_shader, stride);
                        let rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                        let mut bridge = c.bridge.lock().unwrap();
                        let mut gpu = c.gpu.lock().unwrap();
                        let textures = resolve_bound_textures(mem, &st, &mut bridge, &mut *gpu);
                        bridge.submit_3d_batch(
                            &mut *gpu,
                            prim,
                            &vbytes,
                            layout,
                            None,
                            vertex_count,
                            &textures,
                            &uniforms,
                            &vs_wgsl,
                            &fs_wgsl,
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
            "D3DDevice_DrawIndexedVertices",
            Arc::new(move |cpu, mem, _| {
                // (PrimitiveType, IndexCount, pIndexData)
                let prim_type = read_stack_arg(cpu, mem, 0)?;
                let index_count = read_stack_arg(cpu, mem, 1)?;
                let p_index_data = read_stack_arg(cpu, mem, 2)?;

                flush_pending_guest_pushbuffer(mem, &c)?;

                if index_count > 0 {
                    let st = c.state.lock().unwrap();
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
                    let indices = read_u16_indices(mem, idx_va, index_count, 0)?;
                    let (vb_va, stride) = st.vertex_streams[0];
                    if vb_va != 0 && stride > 0 && !indices.is_empty() {
                        let max_idx = indices.iter().copied().max().unwrap_or(0) as u32;
                        let vertex_count = max_idx.saturating_add(1);
                        let data_va = st
                            .resources
                            .get(&vb_va)
                            .map(|info| info.data_va)
                            .unwrap_or(0);
                        let data_va = if data_va != 0 {
                            data_va
                        } else {
                            mem.read_u32(vb_va.wrapping_add(4))?
                        };
                        let base_byte = st.indices_base.saturating_mul(stride);
                        let byte_len = vertex_count.saturating_mul(stride) as usize;
                        let mut vbytes = vec![0u8; byte_len];
                        mem.read_bytes(data_va.wrapping_add(base_byte), &mut vbytes)?;

                        let prim = d3d_primitive_to_xbox(prim_type);
                        let vs_wgsl = default_vs_wgsl(&st);
                        let fs_wgsl = default_fs_wgsl(&st);
                        let uniforms = build_fixed_vertex_uniforms(&st);
                        let layout = vertex_layout_from_fvf(st.active_vertex_shader, stride);
                        let rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                        let mut bridge = c.bridge.lock().unwrap();
                        let mut gpu = c.gpu.lock().unwrap();
                        let textures = resolve_bound_textures(mem, &st, &mut bridge, &mut *gpu);
                        bridge.submit_3d_batch(
                            &mut *gpu,
                            prim,
                            &vbytes,
                            layout,
                            Some(&indices),
                            vertex_count,
                            &textures,
                            &uniforms,
                            &vs_wgsl,
                            &fs_wgsl,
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

                    let st = c.state.lock().unwrap();
                    let prim = d3d_primitive_to_xbox(prim_type);
                    let mut rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                    let mut bridge = c.bridge.lock().unwrap();
                    let mut gpu = c.gpu.lock().unwrap();
                    // Retail Burnout 3 uses pre-transformed 2D vertices (`stride == 24`:
                    // pos.xy, u/z, v/rhw, ARGB diffuse at +16, pad at +20) via `DrawVerticesUP`.
                    if stride == 24
                        && (st.active_vertex_shader == 0x08
                            || (st.active_vertex_shader & 0x0E) == 0x04)
                    {
                        let resolved_tex = resolve_guest_d3d_texture(mem, st.bound_textures[0])
                            .or_else(|| {
                                let fallback_va = mem.read_u32(0x004A_1B78).unwrap_or(0);
                                resolve_guest_d3d_texture(mem, fallback_va)
                            });
                        let mut bound_tex: Option<TextureId> = None;
                        let mut tex_wh = (1.0f32, 1.0f32);
                        if let Some((data_va, tw, th, xfmt, byte_len)) = resolved_tex {
                            let mut raw = vec![0u8; byte_len];
                            if mem.read_bytes(data_va, &mut raw).is_ok() {
                                let palette_opt: Option<[[u8; 4]; 256]> = if xfmt == XboxTexFormat::P8 {
                                    let pal_va = st.bound_palettes[0];
                                    let pal_data_va = if pal_va != 0 {
                                        mem.read_u32(pal_va.wrapping_add(4)).unwrap_or(0)
                                    } else {
                                        0
                                    };
                                    if pal_data_va != 0 {
                                        let mut pbuf = [0u8; 1024];
                                        if mem.read_bytes(pal_data_va, &mut pbuf).is_ok() {
                                            let mut pal = [[0u8; 4]; 256];
                                            for (i, slot) in pal.iter_mut().enumerate() {
                                                let o = i * 4;
                                                *slot = [pbuf[o], pbuf[o + 1], pbuf[o + 2], pbuf[o + 3]];
                                            }
                                            Some(pal)
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                if let Ok(tid) = bridge.upload_or_get_guest_texture(
                                    &mut *gpu,
                                    data_va,
                                    tw,
                                    th,
                                    xfmt,
                                    &raw,
                                    palette_opt.as_ref(),
                                ) {
                                    bound_tex = Some(tid);
                                    tex_wh = (tw as f32, th as f32);
                                }
                            }
                        }

                        let has_tex = bound_tex.is_some();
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
                        let vs_wgsl = default_vs_wgsl(&st);
                        let fs_wgsl = default_fs_wgsl(&st);
                        let uniforms = build_fixed_vertex_uniforms(&st);
                        let layout = vertex_layout_from_fvf(st.active_vertex_shader, stride);
                        let textures = resolve_bound_textures(mem, &st, &mut bridge, &mut *gpu);
                        bridge.submit_3d_batch(
                            &mut *gpu,
                            prim,
                            &vbytes,
                            layout,
                            None,
                            vertex_count,
                            &textures,
                            &uniforms,
                            &vs_wgsl,
                            &fs_wgsl,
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

                    let st = c.state.lock().unwrap();
                    let prim = d3d_primitive_to_xbox(prim_type);
                    let vs_wgsl = default_vs_wgsl(&st);
                    let fs_wgsl = default_fs_wgsl(&st);
                    let uniforms = build_fixed_vertex_uniforms(&st);
                    let layout = vertex_layout_from_fvf(st.active_vertex_shader, stride);
                    let rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                    let mut bridge = c.bridge.lock().unwrap();
                    let mut gpu = c.gpu.lock().unwrap();
                    let textures = resolve_bound_textures(mem, &st, &mut bridge, &mut *gpu);
                    bridge.submit_3d_batch(
                        &mut *gpu,
                        prim,
                        &vbytes,
                        layout,
                        Some(&indices),
                        num_vertices,
                        &textures,
                        &uniforms,
                        &vs_wgsl,
                        &fs_wgsl,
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
        let bytes = build_fixed_vertex_uniforms(&st);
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
