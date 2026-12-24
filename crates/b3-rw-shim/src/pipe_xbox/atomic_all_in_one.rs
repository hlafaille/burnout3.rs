//! RenderWare 3.6 Xbox `XboxAtomicAllInOne.csl` pipeline node shim.
//!
//! Handles pre-instanced Xbox native geometry (`rpGEOMETRYNATIVE = 0x0100_0000`) by reading
//! `RxXboxInstanceData` headers directly instead of dereferencing `morphTarget->verts == NULL`.

use std::sync::Arc;

use b3_gpu_bridge::encoder::XboxPrimitiveType;
use b3_platform::gpu::{VertexAttribute, VertexFormat, VertexLayout};
use b3_runtime::{Abi, DispatchTable, ExecTrap, GuestMemory, read_stack_arg, return_with_abi};
use glam::{Mat4, Vec3};

use super::PipeXboxContext;
use super::lights::{LightAccum, read_world_lights};
use super::pixelshader::{ATOMIC_VERTEX_WGSL, MaterialProps, build_atomic_combiner_wgsl};
use super::vtxfmt::read_rw_matrix_as_mat4;

/// RenderWare `rpGEOMETRYNATIVE` flag indicating pre-instanced Xbox native vertex buffers.
pub const RP_GEOMETRY_NATIVE: u32 = 0x0100_0000;

/// Byte stride of an unpacked GPU vertex emitted to [`ATOMIC_VERTEX_WGSL`].
const GPU_ATOMIC_VERTEX_STRIDE: u32 = 36;

/// Minimum guest vertex stride containing position (`12`), packed normal (`4`), color (`4`), and UV0 (`8`).
const MIN_XBOX_NATIVE_VERTEX_STRIDE: u32 = 28;

/// Byte stride of a guest `RxXboxMeshHeader` entry inside `RxXboxInstanceData`.
const XBOX_MESH_HEADER_STRIDE: u32 = 32;

/// Material flag bit inside `RxXboxMeshHeader.material_flags` enabling car envmap reflections.
const MATERIAL_FLAG_ENVMAP: u32 = 0x0000_0001;

/// Unpacks a signed `11-11-10` Xbox `D3DVSDT_NORMPACKED3` normal into normalized `[-1.0, 1.0]` floats.
///
/// Bit layout:
/// - `bits 0..11`: signed `x` divided by `1023.0`
/// - `bits 11..22`: signed `y` divided by `1023.0`
/// - `bits 22..32`: signed `z` divided by `511.0`
pub fn unpack_xbox_normpacked3(packed: u32) -> [f32; 3] {
    let raw_x = (packed & 0x07FF) as i32;
    let raw_y = ((packed >> 11) & 0x07FF) as i32;
    let raw_z = ((packed >> 22) & 0x03FF) as i32;

    let sx = (raw_x << 21) >> 21;
    let sy = (raw_y << 21) >> 21;
    let sz = (raw_z << 22) >> 22;

    let nx = (sx as f32 / 1023.0).clamp(-1.0, 1.0);
    let ny = (sy as f32 / 1023.0).clamp(-1.0, 1.0);
    let nz = (sz as f32 / 511.0).clamp(-1.0, 1.0);

    [nx, ny, nz]
}

fn atomic_vertex_layout() -> VertexLayout {
    VertexLayout {
        stride: GPU_ATOMIC_VERTEX_STRIDE,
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
        ],
    }
}

fn map_xbox_prim_type(prim: u32) -> XboxPrimitiveType {
    match prim {
        1 => XboxPrimitiveType::LineList,
        2 => XboxPrimitiveType::LineStrip,
        3 => XboxPrimitiveType::TriangleList,
        4 => XboxPrimitiveType::TriangleStrip,
        5 => XboxPrimitiveType::TriangleFan,
        6 => XboxPrimitiveType::PointList,
        _ => XboxPrimitiveType::TriangleList,
    }
}

fn push_mat4_le(out: &mut Vec<u8>, m: &Mat4) {
    for f in m.to_cols_array() {
        out.extend_from_slice(&f.to_le_bytes());
    }
}

fn push_vec4_le(out: &mut Vec<u8>, v: [f32; 4]) {
    for f in v {
        out.extend_from_slice(&f.to_le_bytes());
    }
}

fn build_atomic_uniforms(
    wvp: &Mat4,
    world: &Mat4,
    lights: &LightAccum,
    props: &MaterialProps,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(208);
    push_mat4_le(&mut out, wvp);
    push_mat4_le(&mut out, world);

    push_vec4_le(
        &mut out,
        [lights.ambient[0], lights.ambient[1], lights.ambient[2], 1.0],
    );

    let (dir, color) = if let Some(first) = lights.directionals.first() {
        (first.dir, first.color)
    } else {
        (Vec3::new(0.0, -1.0, 0.0), [0.0, 0.0, 0.0])
    };
    push_vec4_le(&mut out, [dir.x, dir.y, dir.z, 0.0]);
    push_vec4_le(&mut out, [color[0], color[1], color[2], 1.0]);

    push_vec4_le(
        &mut out,
        [
            props.base_color[0] as f32 / 255.0,
            props.base_color[1] as f32 / 255.0,
            props.base_color[2] as f32 / 255.0,
            props.base_color[3] as f32 / 255.0,
        ],
    );
    push_vec4_le(
        &mut out,
        [
            props.ambient,
            props.diffuse,
            props.specular,
            if props.envmap_enabled { 1.0 } else { 0.0 },
        ],
    );
    out
}

fn unpack_argb_to_rgba_u8(argb: u32) -> [u8; 4] {
    [
        ((argb >> 16) & 0xFF) as u8,
        ((argb >> 8) & 0xFF) as u8,
        (argb & 0xFF) as u8,
        ((argb >> 24) & 0xFF) as u8,
    ]
}

fn read_native_vertices(
    mem: &GuestMemory,
    vertex_buf_va: u32,
    stride: u32,
    count: usize,
) -> Result<Vec<u8>, ExecTrap> {
    let mut out = Vec::with_capacity(count * GPU_ATOMIC_VERTEX_STRIDE as usize);
    for i in 0..count {
        let base = vertex_buf_va.wrapping_add((i as u32).wrapping_mul(stride));
        let x = mem.read_f32(base)?;
        let y = mem.read_f32(base.wrapping_add(0x04))?;
        let z = mem.read_f32(base.wrapping_add(0x08))?;

        let packed_n = mem.read_u32(base.wrapping_add(0x0C))?;
        let [nx, ny, nz] = unpack_xbox_normpacked3(packed_n);

        let color_argb = mem.read_u32(base.wrapping_add(0x10))?;
        let color_rgba = unpack_argb_to_rgba_u8(color_argb);

        let u = mem.read_f32(base.wrapping_add(0x14))?;
        let v = mem.read_f32(base.wrapping_add(0x18))?;

        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
        out.extend_from_slice(&z.to_le_bytes());
        out.extend_from_slice(&nx.to_le_bytes());
        out.extend_from_slice(&ny.to_le_bytes());
        out.extend_from_slice(&nz.to_le_bytes());
        out.extend_from_slice(&color_rgba);
        out.extend_from_slice(&u.to_le_bytes());
        out.extend_from_slice(&v.to_le_bytes());
    }
    Ok(out)
}

fn read_u16_indices(mem: &GuestMemory, base_va: u32, count: usize) -> Result<Vec<u16>, ExecTrap> {
    let mut indices = Vec::with_capacity(count);
    for i in 0..count {
        indices.push(mem.read_u16(base_va.wrapping_add((i * 2) as u32))?);
    }
    Ok(indices)
}

/// Reads a pre-instanced RenderWare Xbox `RpAtomic` and submits all native meshes to `ctx`.
///
/// Guest `RpAtomic` layout:
/// - `+0x00`: `geometry_va` (`u32`)
/// - `+0x04`: `frame_va` (`u32`, optional `RwMatrix` local-to-world transform)
///
/// Guest `RpGeometry` layout:
/// - `+0x00`: `flags` (`u32`, checked against [`RP_GEOMETRY_NATIVE`])
/// - `+0x04`: `morph_target_verts_va` (`u32`, never dereferenced when `RP_GEOMETRY_NATIVE` is set)
/// - `+0x08`: `num_meshes` (`u32`)
/// - `+0x0C`: `native_inst_va` (`u32`, pointer to `RxXboxInstanceData`)
///
/// Guest `RxXboxInstanceData` layout:
/// - `+0x00`: `prim_type` (`u32`)
/// - `+0x04`: `vertex_buf_va` (`u32`)
/// - `+0x08`: `vertex_stride` (`u32`, must be `>= 28`)
/// - `+0x0C`: `vertex_count` (`u32`)
/// - `+0x10`: `num_mesh_entries` (`u32`, falls back to `RpGeometry.num_meshes` when `0`)
/// - `+0x14`: `mesh_entries_va` (`u32`)
///
/// Each 32-byte `RxXboxMeshHeader` entry contains:
/// - `+0x00`: `index_buf_va` (`u32`)
/// - `+0x04`: `num_indices` (`u32`)
/// - `+0x08`: `material_color` (`u32`, Xbox ARGB `0xAARRGGBB`)
/// - `+0x0C`: `texture_va` (`u32`)
/// - `+0x10`: `ambient` (`f32`)
/// - `+0x14`: `diffuse` (`f32`)
/// - `+0x18`: `specular` (`f32`)
/// - `+0x1C`: `material_flags` (`u32`, bit 0 enables envmap reflections)
pub fn submit_atomic_meshes(
    mem: &GuestMemory,
    ctx: &PipeXboxContext,
    atomic_va: u32,
    world_va: u32,
) -> Result<usize, ExecTrap> {
    if atomic_va == 0 {
        return Ok(0);
    }

    let geometry_va = mem.read_u32(atomic_va)?;
    if geometry_va == 0 {
        return Ok(0);
    }
    let frame_va = mem.read_u32(atomic_va.wrapping_add(0x04))?;
    let ltm = if frame_va != 0 {
        read_rw_matrix_as_mat4(mem, frame_va)?
    } else {
        Mat4::IDENTITY
    };

    let flags = mem.read_u32(geometry_va)?;
    // Explicitly skip morphTarget->verts (+0x04) when geometry is pre-instanced native Xbox data.
    let geom_num_meshes = mem.read_u32(geometry_va.wrapping_add(0x08))?;
    let native_inst_va = mem.read_u32(geometry_va.wrapping_add(0x0C))?;

    if (flags & RP_GEOMETRY_NATIVE) == 0 || native_inst_va == 0 {
        return Ok(0);
    }

    let prim_type = mem.read_u32(native_inst_va)?;
    let vertex_buf_va = mem.read_u32(native_inst_va.wrapping_add(0x04))?;
    let vertex_stride = mem.read_u32(native_inst_va.wrapping_add(0x08))?;
    let vertex_count = mem.read_u32(native_inst_va.wrapping_add(0x0C))? as usize;
    let inst_num_meshes = mem.read_u32(native_inst_va.wrapping_add(0x10))?;
    let mesh_entries_va = mem.read_u32(native_inst_va.wrapping_add(0x14))?;

    let num_meshes = if inst_num_meshes > 0 {
        inst_num_meshes
    } else {
        geom_num_meshes
    } as usize;

    if vertex_buf_va == 0
        || vertex_count == 0
        || vertex_stride < MIN_XBOX_NATIVE_VERTEX_STRIDE
        || mesh_entries_va == 0
        || num_meshes == 0
    {
        return Ok(0);
    }

    let lights = read_world_lights(mem, world_va)?;
    let vertex_bytes = read_native_vertices(mem, vertex_buf_va, vertex_stride, vertex_count)?;
    let layout = atomic_vertex_layout();
    let prim = map_xbox_prim_type(prim_type);
    let wvp = ctx.view_proj() * ltm;

    let mut bridge = ctx.bridge.lock().expect("GpuBridge mutex poisoned");
    let mut gpu = ctx.gpu.lock().expect("GpuDevice mutex poisoned");

    let mut submitted = 0usize;
    for i in 0..num_meshes {
        let entry_va = mesh_entries_va.wrapping_add((i as u32) * XBOX_MESH_HEADER_STRIDE);
        let index_buf_va = mem.read_u32(entry_va)?;
        let num_indices = mem.read_u32(entry_va.wrapping_add(0x04))? as usize;
        let material_color = mem.read_u32(entry_va.wrapping_add(0x08))?;
        let texture_va = mem.read_u32(entry_va.wrapping_add(0x0C))?;
        let ambient = mem.read_f32(entry_va.wrapping_add(0x10))?;
        let diffuse = mem.read_f32(entry_va.wrapping_add(0x14))?;
        let specular = mem.read_f32(entry_va.wrapping_add(0x18))?;
        let material_flags = mem.read_u32(entry_va.wrapping_add(0x1C))?;

        let indices = if index_buf_va != 0 && num_indices > 0 {
            Some(read_u16_indices(mem, index_buf_va, num_indices)?)
        } else {
            None
        };

        let props = MaterialProps {
            base_color: unpack_argb_to_rgba_u8(material_color),
            texture_va,
            ambient,
            diffuse,
            specular,
            envmap_enabled: (material_flags & MATERIAL_FLAG_ENVMAP) != 0,
        };

        let fs_wgsl = build_atomic_combiner_wgsl(&props);
        let uniform_bytes = build_atomic_uniforms(&wvp, &ltm, &lights, &props);

        bridge.submit_3d_batch(
            &mut *gpu,
            prim,
            &vertex_bytes,
            layout.clone(),
            indices.as_deref(),
            vertex_count as u32,
            &[],
            &uniform_bytes,
            ATOMIC_VERTEX_WGSL,
            &fs_wgsl,
            &ctx.default_state,
        );
        submitted += 1;
    }

    Ok(submitted)
}

/// Registers `rw::pipe_xbox::XboxAtomicAllInOne::node_body` into `table`.
pub fn register(table: &mut DispatchTable, ctx: Arc<PipeXboxContext>) {
    // cdecl: XboxAtomicAllInOne(atomic_va, world_va) -> num_submitted_meshes
    table.register_native_symbol(
        "rw::pipe_xbox::XboxAtomicAllInOne::node_body",
        Arc::new(move |cpu, mem, _table| {
            let atomic_va = read_stack_arg(cpu, mem, 0)?;
            let world_va = read_stack_arg(cpu, mem, 1)?;
            let count = submit_atomic_meshes(mem, &ctx, atomic_va, world_va)?;
            return_with_abi(cpu, mem, Abi::Cdecl, count as u32)?;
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

    use super::*;

    #[derive(Default)]
    struct RecordingGpu {
        next_id: u64,
        buffers: HashMap<BufferId, Vec<u8>>,
        shaders: Vec<(ShaderStage, String)>,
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
        fn create_shader_wgsl(&mut self, stage: ShaderStage, wgsl_source: &str) -> ShaderId {
            self.shaders.push((stage, wgsl_source.to_string()));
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

    fn pack_normpacked3(x: i32, y: i32, z: i32) -> u32 {
        let bx = (x as u32) & 0x07FF;
        let by = (y as u32) & 0x07FF;
        let bz = (z as u32) & 0x03FF;
        bx | (by << 11) | (bz << 22)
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
    fn unpacks_11_11_10_normals_and_renders_native_instanced_atomic_meshes() {
        // 1. Verify signed 11-11-10 bitfield unpacking.
        assert_eq!(unpack_xbox_normpacked3(0), [0.0, 0.0, 0.0]);
        let pos_max = unpack_xbox_normpacked3(pack_normpacked3(1023, 1023, 511));
        assert!((pos_max[0] - 1.0).abs() < 1e-6);
        assert!((pos_max[1] - 1.0).abs() < 1e-6);
        assert!((pos_max[2] - 1.0).abs() < 1e-6);

        let neg_max = unpack_xbox_normpacked3(pack_normpacked3(-1023, -512, -511));
        assert!((neg_max[0] + 1.0).abs() < 1e-6);
        assert!((neg_max[1] - (-512.0 / 1023.0)).abs() < 1e-5);
        assert!((neg_max[2] + 1.0).abs() < 1e-6);

        // 2. Build a native pre-instanced RpAtomic where morphTarget->verts == NULL (0).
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
        pipe_ctx.set_view_proj(Mat4::IDENTITY);

        let mut table = DispatchTable::new();
        register(&mut table, Arc::clone(&pipe_ctx));

        let node_va = 0x0051_0000;
        table.bind_manifest(&SymbolManifest {
            symbols: vec![SymbolDef {
                key: "rw::pipe_xbox::XboxAtomicAllInOne::node_body".into(),
                va: node_va,
                size: 0x10,
                module: "rwcore".into(),
                abi: Abi::Cdecl,
                default_mode: DefaultMode::NativeRust,
            }],
        });

        let atomic_va = 0x0021_0000;
        let geom_va = 0x0021_0100;
        let frame_va = 0x0021_0200;
        let inst_va = 0x0021_0300;
        let vb_va = 0x0021_0400;
        let mesh_va = 0x0021_0500;
        let ib0_va = 0x0021_0600;
        let ib1_va = 0x0021_0620;
        let world_va = 0x0021_0700;
        let lights_va = 0x0021_0800;

        write_rw_matrix(&mem, frame_va, Mat4::from_translation(Vec3::new(2.0, 0.0, 0.0)));

        // RpAtomic header
        mem.write_u32(atomic_va, geom_va).unwrap();
        mem.write_u32(atomic_va + 0x04, frame_va).unwrap();

        // RpGeometry header: RP_GEOMETRY_NATIVE set, morphTarget->verts == NULL (0).
        mem.write_u32(geom_va, RP_GEOMETRY_NATIVE).unwrap();
        mem.write_u32(geom_va + 0x04, 0).unwrap(); // morphTarget->verts == NULL
        mem.write_u32(geom_va + 0x08, 2).unwrap();
        mem.write_u32(geom_va + 0x0C, inst_va).unwrap();

        // RxXboxInstanceData header (TriangleList, 3 vertices, 28-byte stride, 2 meshes).
        mem.write_u32(inst_va, 3).unwrap();
        mem.write_u32(inst_va + 0x04, vb_va).unwrap();
        mem.write_u32(inst_va + 0x08, 28).unwrap();
        mem.write_u32(inst_va + 0x0C, 3).unwrap();
        mem.write_u32(inst_va + 0x10, 2).unwrap();
        mem.write_u32(inst_va + 0x14, mesh_va).unwrap();

        let packed_up = pack_normpacked3(0, 1023, 0);
        let verts = [
            (0.0f32, 0.0f32, 0.0f32, packed_up, 0xFFFF_0000u32, 0.0f32, 0.0f32),
            (1.0f32, 0.0f32, 0.0f32, packed_up, 0xFF00_FF00u32, 1.0f32, 0.0f32),
            (0.0f32, 1.0f32, 0.0f32, packed_up, 0xFF00_00FFu32, 0.5f32, 1.0f32),
        ];
        for (i, (x, y, z, pn, col, u, v)) in verts.iter().enumerate() {
            let va = vb_va + (i as u32) * 28;
            mem.write_f32(va, *x).unwrap();
            mem.write_f32(va + 0x04, *y).unwrap();
            mem.write_f32(va + 0x08, *z).unwrap();
            mem.write_u32(va + 0x0C, *pn).unwrap();
            mem.write_u32(va + 0x10, *col).unwrap();
            mem.write_f32(va + 0x14, *u).unwrap();
            mem.write_f32(va + 0x18, *v).unwrap();
        }

        for (i, idx) in [0u16, 1, 2].iter().enumerate() {
            mem.write_u16(ib0_va + (i as u32) * 2, *idx).unwrap();
            mem.write_u16(ib1_va + (i as u32) * 2, *idx).unwrap();
        }

        // Mesh 0: textured base material (no envmap).
        mem.write_u32(mesh_va, ib0_va).unwrap();
        mem.write_u32(mesh_va + 0x04, 3).unwrap();
        mem.write_u32(mesh_va + 0x08, 0xFFFF_FFFF).unwrap();
        mem.write_u32(mesh_va + 0x0C, 0x0040_0000).unwrap();
        mem.write_f32(mesh_va + 0x10, 0.4).unwrap();
        mem.write_f32(mesh_va + 0x14, 0.8).unwrap();
        mem.write_f32(mesh_va + 0x18, 0.0).unwrap();
        mem.write_u32(mesh_va + 0x1C, 0).unwrap();

        // Mesh 1: car paint with envmap reflection enabled.
        let m1 = mesh_va + XBOX_MESH_HEADER_STRIDE;
        mem.write_u32(m1, ib1_va).unwrap();
        mem.write_u32(m1 + 0x04, 3).unwrap();
        mem.write_u32(m1 + 0x08, 0xFFCC_2211).unwrap();
        mem.write_u32(m1 + 0x0C, 0x0040_1000).unwrap();
        mem.write_f32(m1 + 0x10, 0.3).unwrap();
        mem.write_f32(m1 + 0x14, 0.9).unwrap();
        mem.write_f32(m1 + 0x18, 0.75).unwrap();
        mem.write_u32(m1 + 0x1C, MATERIAL_FLAG_ENVMAP).unwrap();

        // World lighting: ambient + 1 directional light.
        mem.write_f32(world_va, 0.2).unwrap();
        mem.write_f32(world_va + 0x04, 0.2).unwrap();
        mem.write_f32(world_va + 0x08, 0.25).unwrap();
        mem.write_u32(world_va + 0x0C, 1).unwrap();
        mem.write_u32(world_va + 0x10, lights_va).unwrap();

        mem.write_f32(lights_va, 0.0).unwrap();
        mem.write_f32(lights_va + 0x04, -1.0).unwrap();
        mem.write_f32(lights_va + 0x08, 0.0).unwrap();
        mem.write_f32(lights_va + 0x0C, 1.0).unwrap();
        mem.write_f32(lights_va + 0x10, 0.95).unwrap();
        mem.write_f32(lights_va + 0x14, 0.85).unwrap();

        let mut cpu = CpuContext::new(0x0010_0000, 0x0030_0000);
        let submitted = table
            .call_guest(&mut cpu, &mem, Abi::Cdecl, node_va, &[atomic_va, world_va])
            .unwrap();
        assert_eq!(submitted, 2);

        let gpu_guard = gpu.lock().unwrap();
        assert_eq!(gpu_guard.draws.len(), 2);

        // Verify unpacked normal (0, 1, 0) in vertex buffer bytes of draw 0.
        let vb0 = &gpu_guard.buffers[&gpu_guard.draws[0].vertex_buffer];
        assert_eq!(vb0.len(), 3 * GPU_ATOMIC_VERTEX_STRIDE as usize);
        let nx = f32::from_le_bytes(vb0[12..16].try_into().unwrap());
        let ny = f32::from_le_bytes(vb0[16..20].try_into().unwrap());
        let nz = f32::from_le_bytes(vb0[20..24].try_into().unwrap());
        assert!(nx.abs() < 1e-6);
        assert!((ny - 1.0).abs() < 1e-6);
        assert!(nz.abs() < 1e-6);

        // Verify envmap stage was emitted for mesh 1 fragment shader.
        let envmap_fs = gpu_guard
            .shaders
            .iter()
            .filter(|(s, _)| *s == ShaderStage::Fragment)
            .map(|(_, src)| src.as_str())
            .any(|src| src.contains("textureSample(tex1, samp1, in.uv1)"));
        assert!(envmap_fs);
    }
}
