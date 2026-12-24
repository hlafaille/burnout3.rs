//! RenderWare 3.6 Xbox World Sector All-In-One pipeline node shim (`XboxWorldSectorAllInOne`).

use std::sync::Arc;

use b3_platform::gpu::{BlendFactor, TextureId, VertexAttribute, VertexFormat, VertexLayout};
use b3_runtime::{Abi, DispatchTable, ExecTrap, GuestMemory, MemFault, read_stack_arg, return_with_abi};
use glam::Mat4;

use super::PipeXboxContext;
use super::native_world::{
    NativeWorldMesh, WORLD_SECTOR_VERTEX_SIZE, WorldSectorVertex, parse_native_world_sector,
};
use super::vtxfmt::read_rw_matrix_as_mat4;

/// WGSL vertex shader for dual-UV native Xbox world sector geometry with vertex colors.
pub const WORLD_SECTOR_VERTEX_WGSL: &str = r#"
struct WorldSectorUniforms {
    world_view_proj: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> uniforms: WorldSectorUniforms;

struct WorldSectorVertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) uv0: vec2<f32>,
    @location(4) uv1: vec2<f32>,
};

struct WorldSectorVertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) color0: vec4<f32>,
    @location(1) uv0: vec2<f32>,
    @location(2) uv1: vec2<f32>,
    @location(3) normal: vec3<f32>,
};

@vertex
fn vs_main(in: WorldSectorVertexInput) -> WorldSectorVertexOutput {
    var out: WorldSectorVertexOutput;
    out.position = uniforms.world_view_proj * vec4<f32>(in.position, 1.0);
    out.color0 = in.color;
    out.uv0 = in.uv0;
    out.uv1 = in.uv1;
    out.normal = in.normal;
    return out;
}
"#;

/// WGSL fragment shader combining base texture (`uv0`), lightmap (`uv1`), and vertex-alpha color.
pub const WORLD_SECTOR_FRAGMENT_WGSL: &str = r#"
@group(0) @binding(1) var base_tex: texture_2d<f32>;
@group(0) @binding(2) var base_sampler: sampler;
@group(0) @binding(3) var lightmap_tex: texture_2d<f32>;
@group(0) @binding(4) var lightmap_sampler: sampler;

struct WorldSectorFragmentInput {
    @location(0) color0: vec4<f32>,
    @location(1) uv0: vec2<f32>,
    @location(2) uv1: vec2<f32>,
    @location(3) normal: vec3<f32>,
};

@fragment
fn fs_main(in: WorldSectorFragmentInput) -> @location(0) vec4<f32> {
    let base_sample = textureSample(base_tex, base_sampler, in.uv0);
    let lightmap_sample = textureSample(lightmap_tex, lightmap_sampler, in.uv1);
    let lit_rgb = base_sample.rgb * lightmap_sample.rgb * in.color0.rgb;
    let alpha = base_sample.a * in.color0.a;
    return vec4<f32>(lit_rgb, alpha);
}
"#;

/// Returns the GPU [`VertexLayout`] matching [`pack_world_sector_vertex_bytes`] (44-byte stride).
pub fn world_sector_vertex_layout() -> VertexLayout {
    VertexLayout {
        stride: WORLD_SECTOR_VERTEX_SIZE as u32,
        attributes: vec![
            VertexAttribute {
                location: 0,
                offset: 0,
                format: VertexFormat::Float3,
            },
            VertexAttribute {
                location: 1,
                offset: 12,
                format: VertexFormat::Float3,
            },
            VertexAttribute {
                location: 2,
                offset: 24,
                format: VertexFormat::Unorm8x4,
            },
            VertexAttribute {
                location: 3,
                offset: 28,
                format: VertexFormat::Float2,
            },
            VertexAttribute {
                location: 4,
                offset: 36,
                format: VertexFormat::Float2,
            },
        ],
    }
}

/// Packs [`WorldSectorVertex`] values into little-endian GPU vertex buffer bytes matching
/// [`world_sector_vertex_layout`].
///
/// Guest `color` is Xbox ARGB (`0xAARRGGBB`) and is converted to RGBA byte order for
/// `VertexFormat::Unorm8x4`.
pub fn pack_world_sector_vertex_bytes(verts: &[WorldSectorVertex]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(verts.len() * WORLD_SECTOR_VERTEX_SIZE);
    for v in verts {
        for f in v.pos {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
        for f in v.normal {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
        let r = ((v.color >> 16) & 0xFF) as u8;
        let g = ((v.color >> 8) & 0xFF) as u8;
        let b = (v.color & 0xFF) as u8;
        let a = ((v.color >> 24) & 0xFF) as u8;
        bytes.extend_from_slice(&[r, g, b, a]);
        for f in v.uv0 {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
        for f in v.uv1 {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
    }
    bytes
}

fn mat4_to_le_bytes(m: &Mat4) -> [u8; 64] {
    let cols = m.to_cols_array();
    let mut out = [0u8; 64];
    for (i, f) in cols.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&f.to_le_bytes());
    }
    out
}

fn has_vertex_alpha(verts: &[WorldSectorVertex]) -> bool {
    verts.iter().any(|v| ((v.color >> 24) & 0xFF) < 0xFF)
}

fn read_guest_bytes(mem: &GuestMemory, base_va: u32, len: usize) -> Result<Vec<u8>, MemFault> {
    let mut buf = Vec::with_capacity(len);
    for i in 0..len {
        buf.push(mem.read_u8(base_va.wrapping_add(i as u32))?);
    }
    Ok(buf)
}

/// Submits parsed native Xbox world sector meshes through `ctx.bridge` and returns the number of
/// draw calls emitted.
///
/// For each mesh, `texture_resolver` is invoked for non-zero `texture_va` and `lightmap_va`
/// handles. When any vertex has alpha `< 255`, standard vertex-alpha blending is enabled on the
/// submitted render state.
pub fn submit_world_sector_meshes(
    ctx: &PipeXboxContext,
    meshes: &[NativeWorldMesh],
    ltm: Mat4,
    texture_resolver: impl Fn(u32) -> Option<TextureId>,
) -> Result<usize, ExecTrap> {
    if meshes.is_empty() {
        return Ok(0);
    }

    let wvp = ctx.view_proj() * ltm;
    let uniform_bytes = mat4_to_le_bytes(&wvp);
    let layout = world_sector_vertex_layout();

    let mut bridge = ctx.bridge.lock().expect("GpuBridge mutex poisoned");
    let mut gpu = ctx.gpu.lock().expect("GpuDevice mutex poisoned");

    let mut submitted = 0usize;
    for mesh in meshes {
        if mesh.vertices.is_empty() {
            continue;
        }

        let vertex_bytes = pack_world_sector_vertex_bytes(&mesh.vertices);
        let mut textures = Vec::with_capacity(2);
        if mesh.texture_va != 0
            && let Some(tex_id) = texture_resolver(mesh.texture_va)
        {
            textures.push(tex_id);
        }
        if mesh.lightmap_va != 0
            && let Some(lm_id) = texture_resolver(mesh.lightmap_va)
        {
            textures.push(lm_id);
        }

        let mut state = ctx.default_state.clone();
        if has_vertex_alpha(&mesh.vertices) {
            state.blend_enabled = true;
            state.src_blend = BlendFactor::SrcAlpha;
            state.dst_blend = BlendFactor::OneMinusSrcAlpha;
        }

        let indices = if mesh.indices.is_empty() {
            None
        } else {
            Some(mesh.indices.as_slice())
        };

        bridge.submit_3d_batch(
            &mut *gpu,
            mesh.prim_type,
            &vertex_bytes,
            layout.clone(),
            indices,
            mesh.vertices.len() as u32,
            &textures,
            &uniform_bytes,
            WORLD_SECTOR_VERTEX_WGSL,
            WORLD_SECTOR_FRAGMENT_WGSL,
            &state,
        );
        submitted += 1;
    }

    Ok(submitted)
}

/// Registers `rw::pipe_xbox::XboxWorldSectorAllInOne::node_body` in `table`.
pub fn register(table: &mut DispatchTable, ctx: Arc<PipeXboxContext>) {
    // cdecl: XboxWorldSectorAllInOne(stream_va, stream_len, ltm_va) -> submitted_mesh_count
    table.register_native_symbol(
        "rw::pipe_xbox::XboxWorldSectorAllInOne::node_body",
        Arc::new(move |cpu, mem, _table| {
            let stream_va = read_stack_arg(cpu, mem, 0)?;
            let stream_len = read_stack_arg(cpu, mem, 1)? as usize;
            let ltm_va = read_stack_arg(cpu, mem, 2)?;

            if stream_va == 0 || stream_len == 0 {
                return_with_abi(cpu, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }

            let raw = read_guest_bytes(mem, stream_va, stream_len)?;
            let Ok(meshes) = parse_native_world_sector(&raw) else {
                return_with_abi(cpu, mem, Abi::Cdecl, 0)?;
                return Ok(());
            };

            let ltm = if ltm_va != 0 {
                read_rw_matrix_as_mat4(mem, ltm_va)?
            } else {
                Mat4::IDENTITY
            };

            let submitted = submit_world_sector_meshes(&ctx, &meshes, ltm, |_va| None)?;
            return_with_abi(cpu, mem, Abi::Cdecl, submitted as u32)?;
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use b3_gpu_bridge::encoder::{GpuBridge, RenderStateKey, XboxPrimitiveType};
    use b3_platform::gpu::{
        BufferId, CompareOp, CullMode, DrawCall, GpuDevice, PipelineDesc, PipelineId,
        PrimitiveTopology, ShaderFormatCap, ShaderId, ShaderStage, TextureDesc, TextureId,
    };
    use b3_runtime::{CpuContext, DefaultMode, SymbolDef, SymbolManifest};
    use glam::Vec3;

    use super::*;
    use crate::pipe_xbox::native_world::build_native_world_sector_bytes;

    #[derive(Default)]
    struct RecordingGpu {
        next_id: u64,
        buffers: HashMap<BufferId, Vec<u8>>,
        pipelines: Vec<PipelineDesc>,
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
        fn create_pipeline(&mut self, desc: PipelineDesc) -> PipelineId {
            self.pipelines.push(desc);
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
        mem.write_u32(va + 0x0C, 0).unwrap();
        mem.write_f32(va + 0x10, cols[4]).unwrap();
        mem.write_f32(va + 0x14, cols[5]).unwrap();
        mem.write_f32(va + 0x18, cols[6]).unwrap();
        mem.write_u32(va + 0x1C, 0).unwrap();
        mem.write_f32(va + 0x20, cols[8]).unwrap();
        mem.write_f32(va + 0x24, cols[9]).unwrap();
        mem.write_f32(va + 0x28, cols[10]).unwrap();
        mem.write_u32(va + 0x2C, 0).unwrap();
        mem.write_f32(va + 0x30, cols[12]).unwrap();
        mem.write_f32(va + 0x34, cols[13]).unwrap();
        mem.write_f32(va + 0x38, cols[14]).unwrap();
        mem.write_u32(va + 0x3C, 0).unwrap();
    }

    #[test]
    fn renders_native_xbox_world_sector_with_dual_uv_lightmap() {
        let base_tex_va = 0x0041_0000;
        let lightmap_va = 0x0042_0000;
        let base_tex_id = TextureId(10);
        let lightmap_id = TextureId(20);

        let meshes = vec![NativeWorldMesh {
            material_index: 1,
            texture_va: base_tex_va,
            lightmap_va,
            prim_type: XboxPrimitiveType::TriangleList,
            vertices: vec![
                WorldSectorVertex {
                    pos: [0.0, 0.0, 0.0],
                    normal: [0.0, 1.0, 0.0],
                    color: 0x8011_2233, // vertex alpha < 0xFF enables blending
                    uv0: [0.1, 0.2],
                    uv1: [0.3, 0.4],
                },
                WorldSectorVertex {
                    pos: [10.0, 0.0, 0.0],
                    normal: [0.0, 1.0, 0.0],
                    color: 0xFF44_5566,
                    uv0: [1.0, 0.0],
                    uv1: [0.8, 0.2],
                },
                WorldSectorVertex {
                    pos: [0.0, 0.0, 10.0],
                    normal: [0.0, 1.0, 0.0],
                    color: 0xFF77_8899,
                    uv0: [0.0, 1.0],
                    uv1: [0.2, 0.9],
                },
            ],
            indices: vec![0, 1, 2],
        }];

        let stream_bytes = build_native_world_sector_bytes(&meshes);
        let parsed = parse_native_world_sector(&stream_bytes).expect("parse should succeed");
        assert_eq!(parsed, meshes);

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
        let ltm = Mat4::from_translation(Vec3::new(5.0, 6.0, 7.0));

        // 1. Direct submission with resolved dual textures (base + lightmap).
        let count = submit_world_sector_meshes(&pipe_ctx, &parsed, ltm, |va| match va {
            x if x == base_tex_va => Some(base_tex_id),
            x if x == lightmap_va => Some(lightmap_id),
            _ => None,
        })
        .expect("submit should succeed");
        assert_eq!(count, 1);

        {
            let gpu_guard = gpu.lock().unwrap();
            assert_eq!(gpu_guard.draws.len(), 1);
            let draw = &gpu_guard.draws[0];
            assert_eq!(draw.textures, vec![base_tex_id, lightmap_id]);
            assert_eq!(draw.vertex_count, 3);
            assert_eq!(draw.index_count, 3);
            assert_eq!(draw.uniform_bytes, mat4_to_le_bytes(&(view_proj * ltm)));

            assert_eq!(gpu_guard.pipelines.len(), 1);
            let pipeline = &gpu_guard.pipelines[0];
            assert!(pipeline.blend_enabled);
            assert_eq!(pipeline.src_blend, BlendFactor::SrcAlpha);
            assert_eq!(pipeline.dst_blend, BlendFactor::OneMinusSrcAlpha);

            let vb = &gpu_guard.buffers[&draw.vertex_buffer];
            assert_eq!(vb.len(), 3 * WORLD_SECTOR_VERTEX_SIZE);
            // ARGB 0x8011_2233 -> RGBA [0x11, 0x22, 0x33, 0x80] at offset 24.
            assert_eq!(&vb[24..28], &[0x11, 0x22, 0x33, 0x80]);
            // uv0 = [0.1, 0.2] at offset 28..36.
            assert_eq!(&vb[28..32], &0.1f32.to_le_bytes());
            assert_eq!(&vb[32..36], &0.2f32.to_le_bytes());
            // uv1 = [0.3, 0.4] at offset 36..44.
            assert_eq!(&vb[36..40], &0.3f32.to_le_bytes());
            assert_eq!(&vb[40..44], &0.4f32.to_le_bytes());
        }

        // 2. Dispatch through symbolic registration.
        let mut table = DispatchTable::new();
        register(&mut table, Arc::clone(&pipe_ctx));

        let node_va = 0x0050_0100;
        let manifest = SymbolManifest {
            symbols: vec![SymbolDef {
                key: "rw::pipe_xbox::XboxWorldSectorAllInOne::node_body".into(),
                va: node_va,
                size: 0x10,
                module: "rwcore".into(),
                abi: Abi::Cdecl,
                default_mode: DefaultMode::NativeRust,
            }],
        };
        table.bind_manifest(&manifest);

        let mem = GuestMemory::new();
        let stream_va = 0x0020_0000;
        let ltm_va = 0x0020_1000;
        for (i, &b) in stream_bytes.iter().enumerate() {
            mem.write_u8(stream_va + i as u32, b).unwrap();
        }
        write_rw_matrix(&mem, ltm_va, ltm);

        let mut cpu = CpuContext::new(0x0010_0000, 0x0030_0000);
        let ret = table
            .call_guest(
                &mut cpu,
                &mem,
                Abi::Cdecl,
                node_va,
                &[stream_va, stream_bytes.len() as u32, ltm_va],
            )
            .expect("node_body dispatch should succeed");
        assert_eq!(ret, 1);

        let gpu_guard = gpu.lock().unwrap();
        assert_eq!(gpu_guard.draws.len(), 2);
    }
}
