//! Xbox D3D8 draw-call shims (`DrawVertices`, `DrawIndexedVertices`, `*UP`).

use std::sync::Arc;

use b3_gpu_bridge::encoder::Im2dVertex;
use b3_platform::gpu::{CullMode, PrimitiveTopology, VertexAttribute, VertexFormat, VertexLayout};
use b3_runtime::{Abi, DispatchTable, GuestMemory, read_stack_arg, return_with_abi};

use crate::D3d8Context;
use crate::pushbuffer::{
    build_render_state_key, d3d_primitive_to_xbox, default_fs_wgsl, default_vs_wgsl,
    flush_pending_guest_pushbuffer,
};

const S_OK: u32 = 0;
const D3DFMT_INDEX32: u32 = 102;

fn layout_for_stride(stride: u32) -> VertexLayout {
    let effective_stride = stride.max(12);
    VertexLayout {
        stride: effective_stride,
        attributes: vec![VertexAttribute {
            location: 0,
            offset: 0,
            format: if effective_stride >= 16 {
                VertexFormat::Float4
            } else {
                VertexFormat::Float3
            },
        }],
    }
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
                        let rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                        let mut bridge = c.bridge.lock().unwrap();
                        let mut gpu = c.gpu.lock().unwrap();
                        bridge.submit_3d_batch(
                            &mut *gpu,
                            prim,
                            &vbytes,
                            layout_for_stride(stride),
                            None,
                            vertex_count,
                            &[],
                            &[],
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
                        let rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                        let mut bridge = c.bridge.lock().unwrap();
                        let mut gpu = c.gpu.lock().unwrap();
                        bridge.submit_3d_batch(
                            &mut *gpu,
                            prim,
                            &vbytes,
                            layout_for_stride(stride),
                            Some(&indices),
                            vertex_count,
                            &[],
                            &[],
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
                    // pos.xyz, rhw, ARGB diffuse at +16, pad at +20) via `DrawVerticesUP`.
                    if stride == 24
                        && (st.active_vertex_shader == 0x08
                            || (st.active_vertex_shader & 0x0E) == 0x04)
                    {
                        let verts: Vec<Im2dVertex> = vbytes
                            .chunks_exact(24)
                            .map(|v| {
                                let x = f32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                                let y = f32::from_le_bytes([v[4], v[5], v[6], v[7]]);
                                let z = f32::from_le_bytes([v[8], v[9], v[10], v[11]]);
                                let rhw = f32::from_le_bytes([v[12], v[13], v[14], v[15]]);
                                let color = u32::from_le_bytes([v[16], v[17], v[18], v[19]]);
                                Im2dVertex {
                                    x,
                                    y,
                                    z: z.clamp(0.0, 1.0),
                                    rhw,
                                    color,
                                    u: 0.0,
                                    v: 0.0,
                                }
                            })
                            .collect();
                        rs_key.cull = CullMode::None;
                        rs_key.depth_test = false;
                        rs_key.depth_write = false;
                        bridge.submit_im2d(&mut *gpu, prim, &verts, None, None, &rs_key);
                    } else {
                        let vs_wgsl = default_vs_wgsl(&st);
                        let fs_wgsl = default_fs_wgsl(&st);
                        bridge.submit_3d_batch(
                            &mut *gpu,
                            prim,
                            &vbytes,
                            layout_for_stride(stride),
                            None,
                            vertex_count,
                            &[],
                            &[],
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
                    let rs_key = build_render_state_key(&st, PrimitiveTopology::TriangleList);
                    let mut bridge = c.bridge.lock().unwrap();
                    let mut gpu = c.gpu.lock().unwrap();
                    bridge.submit_3d_batch(
                        &mut *gpu,
                        prim,
                        &vbytes,
                        layout_for_stride(stride),
                        Some(&indices),
                        num_vertices,
                        &[],
                        &[],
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
