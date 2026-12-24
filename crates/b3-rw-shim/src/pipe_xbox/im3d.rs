//! RenderWare 3.6 Xbox Immediate 3D pipeline node shims (`ImmInstance`, `XboxSubmitNoLight`).

use std::sync::Arc;

use b3_gpu_bridge::encoder::XboxPrimitiveType;
use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};
use glam::Mat4;

use super::PipeXboxContext;
use super::vtxfmt::{
    im3d_vertex_layout, pack_im3d_vertex_bytes, read_im3d_vertices, read_rw_matrix_as_mat4,
    write_im3d_vertices,
};

/// Minimal WGSL vertex shader matching [`im3d_vertex_layout`] and a 64-byte `mat4x4<f32>` uniform.
pub const IM3D_VERTEX_WGSL: &str = r#"
struct Im3dUniforms {
    world_view_proj: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> uniforms: Im3dUniforms;

struct Im3dVertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) uv0: vec2<f32>,
};

struct Im3dVertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) color0: vec4<f32>,
    @location(1) uv0: vec2<f32>,
};

@vertex
fn vs_main(in: Im3dVertexInput) -> Im3dVertexOutput {
    var out: Im3dVertexOutput;
    out.position = uniforms.world_view_proj * vec4<f32>(in.position, 1.0);
    out.color0 = in.color;
    out.uv0 = in.uv0;
    return out;
}
"#;

/// Minimal WGSL fragment shader consuming [`IM3D_VERTEX_WGSL`] outputs.
pub const IM3D_FRAGMENT_WGSL: &str = r#"
struct Im3dFragmentInput {
    @location(0) color0: vec4<f32>,
    @location(1) uv0: vec2<f32>,
};

@fragment
fn fs_main(in: Im3dFragmentInput) -> @location(0) vec4<f32> {
    return in.color0;
}
"#;

/// Maps a RenderWare `RwPrimitiveType` integer to [`XboxPrimitiveType`].
pub fn map_rw_primitive_type(rw_prim: u32) -> XboxPrimitiveType {
    match rw_prim {
        1 => XboxPrimitiveType::LineList,
        2 => XboxPrimitiveType::LineStrip,
        3 => XboxPrimitiveType::TriangleList,
        4 => XboxPrimitiveType::TriangleStrip,
        5 => XboxPrimitiveType::TriangleFan,
        6 => XboxPrimitiveType::PointList,
        _ => XboxPrimitiveType::TriangleList,
    }
}

fn read_u16_indices(
    mem: &GuestMemory,
    base_va: u32,
    count: usize,
) -> Result<Vec<u16>, MemFault> {
    let mut indices = Vec::with_capacity(count);
    for i in 0..count {
        let va = base_va.wrapping_add((i * 2) as u32);
        indices.push(mem.read_u16(va)?);
    }
    Ok(indices)
}

fn mat4_to_le_bytes(m: &Mat4) -> [u8; 64] {
    let cols = m.to_cols_array();
    let mut out = [0u8; 64];
    for (i, f) in cols.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&f.to_le_bytes());
    }
    out
}

/// Registers `rw::pipe_xbox::ImmInstance::node_body` and
/// `rw::pipe_xbox::XboxSubmitNoLight::node_body` in `table`.
pub fn register(table: &mut DispatchTable, ctx: Arc<PipeXboxContext>) {
    // cdecl: ImmInstance(pool_va, num_verts, ltm_va, out_buf_va) -> bool (1 on success)
    table.register_native_symbol(
        "rw::pipe_xbox::ImmInstance::node_body",
        Arc::new(move |cpu, mem, _table| {
            let pool_va = read_stack_arg(cpu, mem, 0)?;
            let num_verts = read_stack_arg(cpu, mem, 1)? as usize;
            let ltm_va = read_stack_arg(cpu, mem, 2)?;
            let out_buf_va = read_stack_arg(cpu, mem, 3)?;

            if pool_va == 0 || num_verts == 0 {
                return_with_abi(cpu, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }

            let mut verts = read_im3d_vertices(mem, pool_va, num_verts)?;
            let ltm = if ltm_va != 0 {
                read_rw_matrix_as_mat4(mem, ltm_va)?
            } else {
                Mat4::IDENTITY
            };

            for v in &mut verts {
                let p = ltm.transform_point3(glam::vec3(v.x, v.y, v.z));
                let n = ltm.transform_vector3(glam::vec3(v.nx, v.ny, v.nz));
                v.x = p.x;
                v.y = p.y;
                v.z = p.z;
                v.nx = n.x;
                v.ny = n.y;
                v.nz = n.z;
            }

            if out_buf_va != 0 {
                write_im3d_vertices(mem, out_buf_va, &verts)?;
            }

            return_with_abi(cpu, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );

    // cdecl: XboxSubmitNoLight(prim_type, verts_va, num_verts, indices_va, num_indices, ltm_va) -> bool
    table.register_native_symbol(
        "rw::pipe_xbox::XboxSubmitNoLight::node_body",
        Arc::new(move |cpu, mem, _table| {
            let prim_type = read_stack_arg(cpu, mem, 0)?;
            let verts_va = read_stack_arg(cpu, mem, 1)?;
            let num_verts = read_stack_arg(cpu, mem, 2)? as usize;
            let indices_va = read_stack_arg(cpu, mem, 3)?;
            let num_indices = read_stack_arg(cpu, mem, 4)? as usize;
            let ltm_va = read_stack_arg(cpu, mem, 5)?;

            if verts_va == 0 || num_verts == 0 {
                return_with_abi(cpu, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }

            let verts = read_im3d_vertices(mem, verts_va, num_verts)?;
            let indices = if indices_va != 0 && num_indices > 0 {
                Some(read_u16_indices(mem, indices_va, num_indices)?)
            } else {
                None
            };
            let ltm = if ltm_va != 0 {
                read_rw_matrix_as_mat4(mem, ltm_va)?
            } else {
                Mat4::IDENTITY
            };

            let wvp = ctx.view_proj() * ltm;
            let uniform_bytes = mat4_to_le_bytes(&wvp);
            let vertex_bytes = pack_im3d_vertex_bytes(&verts);
            let layout = im3d_vertex_layout();
            let prim = map_rw_primitive_type(prim_type);

            let mut bridge = ctx.bridge.lock().expect("GpuBridge mutex poisoned");
            let mut gpu = ctx.gpu.lock().expect("GpuDevice mutex poisoned");
            bridge.submit_3d_batch(
                &mut *gpu,
                prim,
                &vertex_bytes,
                layout,
                indices.as_deref(),
                num_verts as u32,
                &[],
                &uniform_bytes,
                IM3D_VERTEX_WGSL,
                IM3D_FRAGMENT_WGSL,
                &ctx.default_state,
            );

            return_with_abi(cpu, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use b3_gpu_bridge::encoder::{GpuBridge, RenderStateKey};
    use b3_platform::gpu::{
        BlendFactor, BufferId, CompareOp, CullMode, DrawCall, GpuDevice, PipelineDesc, PipelineId,
        PrimitiveTopology, ShaderFormatCap, ShaderId, ShaderStage, TextureDesc, TextureId,
    };
    use b3_runtime::{CpuContext, DefaultMode, SymbolDef, SymbolManifest};
    use glam::Vec3;

    use super::*;
    use crate::pipe_xbox::vtxfmt::{RW_IM3D_VERTEX_SIZE, RwIm3DVertexGuest};
    use crate::pipe_xbox::register_all;

    #[derive(Default)]
    struct RecordingGpu {
        next_id: u64,
        buffers: HashMap<BufferId, Vec<u8>>,
        draws: Vec<DrawCall>,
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

    fn write_rw_matrix(mem: &GuestMemory, va: u32, m: Mat4) {
        let cols = m.to_cols_array();
        mem.write_f32(va, cols[0]).unwrap();
        mem.write_f32(va + 0x04, cols[1]).unwrap();
        mem.write_f32(va + 0x08, cols[2]).unwrap();
        mem.write_u32(va + 0x0C, 0xDEAD_0001).unwrap(); // flags (must be skipped)

        mem.write_f32(va + 0x10, cols[4]).unwrap();
        mem.write_f32(va + 0x14, cols[5]).unwrap();
        mem.write_f32(va + 0x18, cols[6]).unwrap();
        mem.write_u32(va + 0x1C, 0xDEAD_0002).unwrap(); // pad1 (must be skipped)

        mem.write_f32(va + 0x20, cols[8]).unwrap();
        mem.write_f32(va + 0x24, cols[9]).unwrap();
        mem.write_f32(va + 0x28, cols[10]).unwrap();
        mem.write_u32(va + 0x2C, 0xDEAD_0003).unwrap(); // pad2 (must be skipped)

        mem.write_f32(va + 0x30, cols[12]).unwrap();
        mem.write_f32(va + 0x34, cols[13]).unwrap();
        mem.write_f32(va + 0x38, cols[14]).unwrap();
        mem.write_u32(va + 0x3C, 0xDEAD_0004).unwrap(); // pad3 (must be skipped)
    }

    #[test]
    fn im3d_submit_no_light_transforms_vertices_and_records_3d_draw() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PipeXboxContext>();

        let mem = GuestMemory::new();
        let gpu = Arc::new(Mutex::new(RecordingGpu::default()));
        let bridge = Arc::new(Mutex::new(GpuBridge::new(640, 480)));
        let default_state = RenderStateKey {
            cull: CullMode::Back,
            depth_test: true,
            depth_write: true,
            depth_op: CompareOp::LessEqual,
            blend_enabled: false,
            src_blend: BlendFactor::One,
            dst_blend: BlendFactor::Zero,
            topology: PrimitiveTopology::TriangleList,
        };
        let pipe_ctx = Arc::new(PipeXboxContext::new(
            Arc::clone(&bridge),
            Arc::clone(&gpu) as Arc<Mutex<dyn GpuDevice + Send>>,
            default_state,
        ));
        let view_proj = Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0));
        pipe_ctx.set_view_proj(view_proj);

        let mut table = DispatchTable::new();
        register_all(&mut table, Arc::clone(&pipe_ctx));

        let inst_va = 0x0050_0000;
        let submit_va = 0x0050_0010;
        let manifest = SymbolManifest {
            symbols: vec![
                SymbolDef {
                    key: "rw::pipe_xbox::ImmInstance::node_body".into(),
                    va: inst_va,
                    size: 0x10,
                    module: "rwcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
                SymbolDef {
                    key: "rw::pipe_xbox::XboxSubmitNoLight::node_body".into(),
                    va: submit_va,
                    size: 0x10,
                    module: "rwcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
            ],
        };
        table.bind_manifest(&manifest);

        let verts = [
            RwIm3DVertexGuest {
                x: 1.0,
                y: 0.0,
                z: 0.0,
                nx: 0.0,
                ny: 1.0,
                nz: 0.0,
                color: 0xFF11_2233,
                u: 0.0,
                v: 0.0,
            },
            RwIm3DVertexGuest {
                x: 0.0,
                y: 2.0,
                z: 0.0,
                nx: 0.0,
                ny: 1.0,
                nz: 0.0,
                color: 0xAA44_5566,
                u: 1.0,
                v: 0.0,
            },
            RwIm3DVertexGuest {
                x: 0.0,
                y: 0.0,
                z: 3.0,
                nx: 0.0,
                ny: 0.0,
                nz: 1.0,
                color: 0xFF77_8899,
                u: 0.5,
                v: 1.0,
            },
        ];

        let pool_va = 0x0020_0000;
        let out_va = 0x0020_0100;
        let ltm_va = 0x0020_0200;
        let indices_va = 0x0020_0300;
        write_im3d_vertices(&mem, pool_va, &verts).unwrap();

        let ltm = Mat4::from_translation(Vec3::new(10.0, 20.0, 30.0));
        write_rw_matrix(&mem, ltm_va, ltm);
        mem.write_u16(indices_va, 0).unwrap();
        mem.write_u16(indices_va + 2, 1).unwrap();
        mem.write_u16(indices_va + 4, 2).unwrap();

        // Confirm read_rw_matrix_as_mat4 skipped flags/pads.
        let parsed_ltm = read_rw_matrix_as_mat4(&mem, ltm_va).unwrap();
        assert_eq!(parsed_ltm, ltm);

        let mut cpu = CpuContext::new(0x0010_0000, 0x0030_0000);

        // 1. ImmInstance transforms vertices by LTM into out_va.
        let inst_ok = table
            .call_guest(
                &mut cpu,
                &mem,
                Abi::Cdecl,
                inst_va,
                &[pool_va, verts.len() as u32, ltm_va, out_va],
            )
            .unwrap();
        assert_eq!(inst_ok, 1);

        let transformed = read_im3d_vertices(&mem, out_va, verts.len()).unwrap();
        assert!((transformed[0].x - 11.0).abs() < 1e-5);
        assert!((transformed[0].y - 20.0).abs() < 1e-5);
        assert!((transformed[0].z - 30.0).abs() < 1e-5);
        assert!((transformed[2].x - 10.0).abs() < 1e-5);
        assert!((transformed[2].y - 20.0).abs() < 1e-5);
        assert!((transformed[2].z - 33.0).abs() < 1e-5);

        // 2. XboxSubmitNoLight records a 3D draw with WVP uniforms and packed vertex bytes.
        let submit_ok = table
            .call_guest(
                &mut cpu,
                &mem,
                Abi::Cdecl,
                submit_va,
                &[3, pool_va, verts.len() as u32, indices_va, 3, ltm_va],
            )
            .unwrap();
        assert_eq!(submit_ok, 1);

        let gpu_guard = gpu.lock().unwrap();
        assert_eq!(gpu_guard.draws.len(), 1);
        let draw = &gpu_guard.draws[0];
        assert_eq!(draw.vertex_count, 3);
        assert_eq!(draw.index_count, 3);

        let expected_wvp = view_proj * ltm;
        assert_eq!(draw.uniform_bytes, mat4_to_le_bytes(&expected_wvp));

        let vb = &gpu_guard.buffers[&draw.vertex_buffer];
        assert_eq!(vb.len(), verts.len() * RW_IM3D_VERTEX_SIZE);
        // Check ARGB -> RGBA conversion on vertex 0 (0xFF11_2233 -> [0x11, 0x22, 0x33, 0xFF]).
        assert_eq!(&vb[24..28], &[0x11, 0x22, 0x33, 0xFF]);
    }
}
