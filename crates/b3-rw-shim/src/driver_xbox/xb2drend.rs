//! RenderWare 3.6 Xbox immediate-mode 2D (`Im2D`) screen-space renderer shims.

use std::sync::{Arc, Mutex};

use b3_gpu_bridge::encoder::{GpuBridge, Im2dVertex, RenderStateKey, XboxPrimitiveType};
use b3_platform::gpu::{GpuDevice, PrimitiveTopology, TextureId};
use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

use super::RwDriverState;

/// Canonical 28-byte Xbox `RwIm2DVertex`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RwIm2DVertex {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub rhw: f32,
    pub emissive_color: u32,
    pub u: f32,
    pub v: f32,
}

const _: () = assert!(std::mem::size_of::<RwIm2DVertex>() == 28);

/// RenderWare 3.6 `RwPrimitiveType` constants.
#[allow(non_snake_case)]
pub mod RwPrimitiveType {
    pub const LINELIST: u32 = 1;
    pub const POLYLINE: u32 = 2;
    pub const TRILIST: u32 = 3;
    pub const TRISTRIP: u32 = 4;
    pub const TRIFAN: u32 = 5;
    pub const POINTLIST: u32 = 6;
}

/// Translates a RenderWare `RwPrimitiveType` constant into an [`XboxPrimitiveType`].
pub fn translate_rw_prim_type(rw_prim: u32) -> XboxPrimitiveType {
    match rw_prim {
        RwPrimitiveType::LINELIST => XboxPrimitiveType::LineList,
        RwPrimitiveType::POLYLINE => XboxPrimitiveType::LineStrip,
        RwPrimitiveType::TRILIST => XboxPrimitiveType::TriangleList,
        RwPrimitiveType::TRISTRIP => XboxPrimitiveType::TriangleStrip,
        RwPrimitiveType::TRIFAN => XboxPrimitiveType::TriangleFan,
        RwPrimitiveType::POINTLIST => XboxPrimitiveType::PointList,
        _ => XboxPrimitiveType::TriangleList,
    }
}

/// Converts a guest 28-byte [`RwIm2DVertex`] into a bridge [`Im2dVertex`].
pub fn to_bridge_im2d_vertex(v: &RwIm2DVertex) -> Im2dVertex {
    Im2dVertex {
        x: v.x,
        y: v.y,
        z: v.z,
        rhw: v.rhw,
        color: v.emissive_color,
        u: v.u,
        v: v.v,
    }
}

/// Reads a single 28-byte Xbox `RwIm2DVertex` from guest memory.
pub fn read_im2d_vertex(mem: &GuestMemory, va: u32) -> Result<RwIm2DVertex, MemFault> {
    Ok(RwIm2DVertex {
        x: mem.read_f32(va)?,
        y: mem.read_f32(va.wrapping_add(4))?,
        z: mem.read_f32(va.wrapping_add(8))?,
        rhw: mem.read_f32(va.wrapping_add(12))?,
        emissive_color: mem.read_u32(va.wrapping_add(16))?,
        u: mem.read_f32(va.wrapping_add(20))?,
        v: mem.read_f32(va.wrapping_add(24))?,
    })
}

/// Writes a single 28-byte Xbox `RwIm2DVertex` into guest memory.
pub fn write_im2d_vertex(
    mem: &GuestMemory,
    va: u32,
    v: &RwIm2DVertex,
) -> Result<(), MemFault> {
    mem.write_f32(va, v.x)?;
    mem.write_f32(va.wrapping_add(4), v.y)?;
    mem.write_f32(va.wrapping_add(8), v.z)?;
    mem.write_f32(va.wrapping_add(12), v.rhw)?;
    mem.write_u32(va.wrapping_add(16), v.emissive_color)?;
    mem.write_f32(va.wrapping_add(20), v.u)?;
    mem.write_f32(va.wrapping_add(24), v.v)?;
    Ok(())
}

/// Reads `count` contiguous 28-byte Xbox `RwIm2DVertex` entries from guest memory.
pub fn read_im2d_vertices(
    mem: &GuestMemory,
    base_va: u32,
    count: u32,
) -> Result<Vec<Im2dVertex>, MemFault> {
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let va = base_va.wrapping_add(i.wrapping_mul(28));
        out.push(to_bridge_im2d_vertex(&read_im2d_vertex(mem, va)?));
    }
    Ok(out)
}

/// Reads `count` little-endian `u16` indices from guest memory.
pub fn read_im2d_indices(
    mem: &GuestMemory,
    base_va: u32,
    count: u32,
) -> Result<Vec<u16>, MemFault> {
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        out.push(mem.read_u16(base_va.wrapping_add(i.wrapping_mul(2)))?);
    }
    Ok(out)
}

/// Submits an immediate-mode 2D primitive draw through [`GpuBridge`].
pub fn render_im2d_primitive(
    bridge: &mut GpuBridge,
    gpu: &mut dyn GpuDevice,
    rw_prim: u32,
    verts: &[Im2dVertex],
    texture: Option<TextureId>,
    state: &RenderStateKey,
) {
    let prim = translate_rw_prim_type(rw_prim);
    bridge.submit_im2d(gpu, prim, verts, None, texture, state);
}

/// Submits an indexed immediate-mode 2D primitive draw through [`GpuBridge`].
pub fn render_im2d_indexed_primitive(
    bridge: &mut GpuBridge,
    gpu: &mut dyn GpuDevice,
    rw_prim: u32,
    verts: &[Im2dVertex],
    indices: &[u16],
    texture: Option<TextureId>,
    state: &RenderStateKey,
) {
    let prim = translate_rw_prim_type(rw_prim);
    bridge.submit_im2d(gpu, prim, verts, Some(indices), texture, state);
}

/// Registers `RwIm2DRenderPrimitive`, `RwIm2DRenderIndexedPrimitive`, `RwIm2DRenderLine`,
/// and `RwIm2DRenderTriangle` symbolic shims into `table`.
pub fn register(
    table: &mut DispatchTable,
    state: Arc<Mutex<RwDriverState>>,
    bridge: Arc<Mutex<GpuBridge>>,
    gpu: Arc<Mutex<dyn GpuDevice>>,
) {
    // RwIm2DRenderPrimitive(primType, vertices_va, numVertices) -> 1
    let p_state = Arc::clone(&state);
    let p_bridge = Arc::clone(&bridge);
    let p_gpu = Arc::clone(&gpu);
    table.register_native_symbol(
        "rw::driver_xbox::RwIm2DRenderPrimitive",
        Arc::new(move |ctx, mem, _table| {
            let rw_prim = read_stack_arg(ctx, mem, 0)?;
            let verts_va = read_stack_arg(ctx, mem, 1)?;
            let num_verts = read_stack_arg(ctx, mem, 2)?;
            if verts_va != 0 && num_verts > 0 {
                let verts = read_im2d_vertices(mem, verts_va, num_verts)?;
                let rs_key = p_state
                    .lock()
                    .expect("RwDriverState mutex poisoned")
                    .to_render_state_key(PrimitiveTopology::TriangleList);
                let mut bridge_guard = p_bridge.lock().expect("GpuBridge mutex poisoned");
                let mut gpu_guard = p_gpu.lock().expect("GpuDevice mutex poisoned");
                render_im2d_primitive(&mut bridge_guard, &mut *gpu_guard, rw_prim, &verts, None, &rs_key);
            }
            return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );

    // RwIm2DRenderIndexedPrimitive(primType, vertices_va, numVertices, indices_va, numIndices) -> 1
    let ip_state = Arc::clone(&state);
    let ip_bridge = Arc::clone(&bridge);
    let ip_gpu = Arc::clone(&gpu);
    table.register_native_symbol(
        "rw::driver_xbox::RwIm2DRenderIndexedPrimitive",
        Arc::new(move |ctx, mem, _table| {
            let rw_prim = read_stack_arg(ctx, mem, 0)?;
            let verts_va = read_stack_arg(ctx, mem, 1)?;
            let num_verts = read_stack_arg(ctx, mem, 2)?;
            let idx_va = read_stack_arg(ctx, mem, 3)?;
            let num_idx = read_stack_arg(ctx, mem, 4)?;
            if verts_va != 0 && num_verts > 0 && idx_va != 0 && num_idx > 0 {
                let verts = read_im2d_vertices(mem, verts_va, num_verts)?;
                let indices = read_im2d_indices(mem, idx_va, num_idx)?;
                let rs_key = ip_state
                    .lock()
                    .expect("RwDriverState mutex poisoned")
                    .to_render_state_key(PrimitiveTopology::TriangleList);
                let mut bridge_guard = ip_bridge.lock().expect("GpuBridge mutex poisoned");
                let mut gpu_guard = ip_gpu.lock().expect("GpuDevice mutex poisoned");
                render_im2d_indexed_primitive(
                    &mut bridge_guard,
                    &mut *gpu_guard,
                    rw_prim,
                    &verts,
                    &indices,
                    None,
                    &rs_key,
                );
            }
            return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );

    // RwIm2DRenderLine(vertices_va, numVertices, vert1, vert2) -> 1
    let l_state = Arc::clone(&state);
    let l_bridge = Arc::clone(&bridge);
    let l_gpu = Arc::clone(&gpu);
    table.register_native_symbol(
        "rw::driver_xbox::RwIm2DRenderLine",
        Arc::new(move |ctx, mem, _table| {
            let verts_va = read_stack_arg(ctx, mem, 0)?;
            let _num_verts = read_stack_arg(ctx, mem, 1)?;
            let i0 = read_stack_arg(ctx, mem, 2)?;
            let i1 = read_stack_arg(ctx, mem, 3)?;
            if verts_va != 0 {
                let v0 = to_bridge_im2d_vertex(&read_im2d_vertex(mem, verts_va.wrapping_add(i0 * 28))?);
                let v1 = to_bridge_im2d_vertex(&read_im2d_vertex(mem, verts_va.wrapping_add(i1 * 28))?);
                let rs_key = l_state
                    .lock()
                    .expect("RwDriverState mutex poisoned")
                    .to_render_state_key(PrimitiveTopology::LineList);
                let mut bridge_guard = l_bridge.lock().expect("GpuBridge mutex poisoned");
                let mut gpu_guard = l_gpu.lock().expect("GpuDevice mutex poisoned");
                render_im2d_primitive(
                    &mut bridge_guard,
                    &mut *gpu_guard,
                    RwPrimitiveType::LINELIST,
                    &[v0, v1],
                    None,
                    &rs_key,
                );
            }
            return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );

    // RwIm2DRenderTriangle(vertices_va, numVertices, vert1, vert2, vert3) -> 1
    table.register_native_symbol(
        "rw::driver_xbox::RwIm2DRenderTriangle",
        Arc::new(move |ctx, mem, _table| {
            let verts_va = read_stack_arg(ctx, mem, 0)?;
            let _num_verts = read_stack_arg(ctx, mem, 1)?;
            let i0 = read_stack_arg(ctx, mem, 2)?;
            let i1 = read_stack_arg(ctx, mem, 3)?;
            let i2 = read_stack_arg(ctx, mem, 4)?;
            if verts_va != 0 {
                let v0 = to_bridge_im2d_vertex(&read_im2d_vertex(mem, verts_va.wrapping_add(i0 * 28))?);
                let v1 = to_bridge_im2d_vertex(&read_im2d_vertex(mem, verts_va.wrapping_add(i1 * 28))?);
                let v2 = to_bridge_im2d_vertex(&read_im2d_vertex(mem, verts_va.wrapping_add(i2 * 28))?);
                let rs_key = state
                    .lock()
                    .expect("RwDriverState mutex poisoned")
                    .to_render_state_key(PrimitiveTopology::TriangleList);
                let mut bridge_guard = bridge.lock().expect("GpuBridge mutex poisoned");
                let mut gpu_guard = gpu.lock().expect("GpuDevice mutex poisoned");
                render_im2d_primitive(
                    &mut bridge_guard,
                    &mut *gpu_guard,
                    RwPrimitiveType::TRILIST,
                    &[v0, v1, v2],
                    None,
                    &rs_key,
                );
            }
            return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use b3_platform::gpu::{
        BufferId, DrawCall, PipelineDesc, PipelineId, ShaderFormatCap, ShaderId, ShaderStage,
        TextureDesc, TextureId,
    };

    use crate::driver_xbox::xbtexdic::{
        D3DFMT_DXT1, build_xbox_native_texture_chunk, read_xbox_native_texture,
    };

    #[derive(Default)]
    struct MockGpu {
        next_id: u64,
        textures: HashMap<TextureId, Vec<u8>>,
        draws: Vec<DrawCall>,
    }

    impl MockGpu {
        fn next(&mut self) -> u64 {
            self.next_id += 1;
            self.next_id
        }
    }

    impl GpuDevice for MockGpu {
        fn shader_format_cap(&self) -> ShaderFormatCap {
            ShaderFormatCap::SpirV
        }
        fn create_texture(&mut self, _desc: TextureDesc) -> TextureId {
            let id = TextureId(self.next());
            self.textures.insert(id, Vec::new());
            id
        }
        fn upload_texture_data(&mut self, id: TextureId, _mip_level: u32, data: &[u8]) {
            self.textures.insert(id, data.to_vec());
        }
        fn destroy_texture(&mut self, id: TextureId) {
            self.textures.remove(&id);
        }
        fn create_buffer(&mut self, _size: usize) -> BufferId {
            BufferId(self.next())
        }
        fn upload_buffer_data(&mut self, _id: BufferId, _offset: usize, _data: &[u8]) {}
        fn destroy_buffer(&mut self, _id: BufferId) {}
        fn create_shader_wgsl(&mut self, _stage: ShaderStage, _wgsl_source: &str) -> ShaderId {
            ShaderId(self.next())
        }
        fn create_pipeline(&mut self, _desc: PipelineDesc) -> PipelineId {
            PipelineId(self.next())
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
    fn reads_xbox_native_txd_chunk_and_renders_im2d_textured_menu_quad() {
        // 4x4 DXT1 green block (c0 = 0x07E0, c1 = 0x0000, selector bits = 0)
        let mut dxt1_block = [0u8; 8];
        dxt1_block[0..2].copy_from_slice(&0x07E0u16.to_le_bytes());

        let chunk = build_xbox_native_texture_chunk(
            "hud_menu_panel",
            "",
            0x1102,
            D3DFMT_DXT1,
            4,
            4,
            16,
            1,
            false,
            None,
            &dxt1_block,
        );
        let parsed = read_xbox_native_texture(&chunk).expect("parse Xbox native texture");
        assert_eq!(parsed.name, "hud_menu_panel");

        let mut bridge = GpuBridge::new(640, 480);
        let mut gpu = MockGpu::default();
        let tex_id = bridge
            .upload_or_get_guest_texture(
                &mut gpu,
                0x0300_0000,
                parsed.width,
                parsed.height,
                parsed.tex_format,
                parsed.base_mip_bytes(),
                parsed.palette_bgra.as_ref(),
            )
            .expect("decode and upload texture");

        // Ensure decoded RGBA uploaded to GPU is pure green.
        let uploaded = gpu.textures.get(&tex_id).expect("texture uploaded");
        assert_eq!(&uploaded[0..4], &[0, 255, 0, 255]);

        // Write 4 guest 28-byte RwIm2DVertex entries for a menu quad and read them back.
        let mem = GuestMemory::new();
        let verts_va = 0x0022_0000;
        let quad = [
            RwIm2DVertex { x: 100.0, y: 100.0, z: 0.0, rhw: 1.0, emissive_color: 0xFFFF_FFFF, u: 0.0, v: 0.0 },
            RwIm2DVertex { x: 300.0, y: 100.0, z: 0.0, rhw: 1.0, emissive_color: 0xFFFF_FFFF, u: 1.0, v: 0.0 },
            RwIm2DVertex { x: 300.0, y: 220.0, z: 0.0, rhw: 1.0, emissive_color: 0xFFFF_FFFF, u: 1.0, v: 1.0 },
            RwIm2DVertex { x: 100.0, y: 220.0, z: 0.0, rhw: 1.0, emissive_color: 0xFFFF_FFFF, u: 0.0, v: 1.0 },
        ];
        for (i, v) in quad.iter().enumerate() {
            write_im2d_vertex(&mem, verts_va + (i as u32) * 28, v).unwrap();
        }
        let readback_verts = read_im2d_vertices(&mem, verts_va, 4).unwrap();
        let indices = [0u16, 1, 2, 0, 2, 3];

        let state = RwDriverState::new();
        let rs_key = state.to_render_state_key(PrimitiveTopology::TriangleList);
        render_im2d_indexed_primitive(
            &mut bridge,
            &mut gpu,
            RwPrimitiveType::TRILIST,
            &readback_verts,
            &indices,
            Some(tex_id),
            &rs_key,
        );

        assert_eq!(gpu.draws.len(), 1);
        assert_eq!(gpu.draws[0].vertex_count, 4);
        assert_eq!(gpu.draws[0].index_count, 6);
        assert_eq!(gpu.draws[0].textures, vec![tex_id]);
    }
}
