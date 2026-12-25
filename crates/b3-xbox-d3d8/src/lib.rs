//! `b3-xbox-d3d8` — Xbox D3D8 (DirectX-8-on-Xbox) driver shim over `b3-gpu-bridge`.

pub mod device;
pub mod draw;
pub mod pushbuffer;
pub mod resources;
pub mod shaders;
pub mod state;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_gpu_bridge::encoder::GpuBridge;
use b3_platform::GpuDevice;
use b3_runtime::DispatchTable;

/// Size of the guest-visible pushbuffer ring allocated by `Direct3D_CreateDevice` (2 MiB).
pub const PUSHBUFFER_RING_SIZE: usize = 2 * 1024 * 1024;

/// Default base virtual address for D3D8 guest-memory allocations.
/// Placed outside `b3_xbox_kernel`'s `GUEST_HEAP_BASE_VA..GUEST_HEAP_LIMIT_VA`
/// (`0x0100_0000..0x6FFF_0000`) and below `KERNEL_DATA_BASE_VA` (`0x7E00_0000`)
/// so kernel heap allocations (e.g. XMV Y/U/V framebuffers) never overwrite `D3DDevice`
/// or the pushbuffer ring.
pub const D3D8_GUEST_HEAP_BASE: u32 = 0x7000_0000;

/// Metadata tracked for each guest-visible `D3DResource` (texture, surface, VB, or IB).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D3dResourceInfo {
    pub va: u32,
    pub data_va: u32,
    pub byte_len: usize,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub ref_count: u32,
}

/// Mutable HLE state for the emulated Xbox Direct3D 8 device.
pub struct D3d8HleState {
    pub p_device_va: u32,
    pub push_base_va: u32,
    pub push_limit_va: u32,
    pub last_consumed_push_va: u32,
    pub render_states: [u32; 192],
    pub tex_stage_states: [[u32; 32]; 4],
    pub bound_textures: [u32; 4],
    pub bound_palettes: [u32; 4],
    pub vertex_streams: [(u32, u32); 16],
    pub indices_va: u32,
    pub indices_base: u32,
    pub resources: HashMap<u32, D3dResourceInfo>,
    pub frame_count: u64,
    pub back_buffer_va: u32,
    pub depth_stencil_va: u32,
    pub viewport: [f32; 6],
    pub transforms: [[f32; 16]; 4],
    pub active_vertex_shader: u32,
    pub active_pixel_shader: u32,
    pub next_shader_handle: u32,
    pub vertex_shaders: HashMap<u32, String>,
    pub pixel_shaders: HashMap<u32, String>,
    pub vs_constants: [[f32; 4]; 192],
    pub ps_constants: [[f32; 4]; 16],
    pub(crate) next_alloc_va: u32,
    pub(crate) scissor: [i32; 4],
}

impl Default for D3d8HleState {
    fn default() -> Self {
        Self::new()
    }
}

impl D3d8HleState {
    /// Creates a zero-initialized Xbox D3D8 HLE state with identity transforms.
    pub fn new() -> Self {
        let mut transforms = [[0.0f32; 16]; 4];
        for m in &mut transforms {
            m[0] = 1.0;
            m[5] = 1.0;
            m[10] = 1.0;
            m[15] = 1.0;
        }
        Self {
            p_device_va: 0,
            push_base_va: 0,
            push_limit_va: 0,
            last_consumed_push_va: 0,
            render_states: [0; 192],
            tex_stage_states: [[0; 32]; 4],
            bound_textures: [0; 4],
            bound_palettes: [0; 4],
            vertex_streams: [(0, 0); 16],
            indices_va: 0,
            indices_base: 0,
            resources: HashMap::new(),
            frame_count: 0,
            back_buffer_va: 0,
            depth_stencil_va: 0,
            viewport: [0.0, 0.0, 640.0, 480.0, 0.0, 1.0],
            transforms,
            active_vertex_shader: 0,
            active_pixel_shader: 0,
            next_shader_handle: 1,
            vertex_shaders: HashMap::new(),
            pixel_shaders: HashMap::new(),
            vs_constants: [[0.0; 4]; 192],
            ps_constants: [[0.0; 4]; 16],
            next_alloc_va: D3D8_GUEST_HEAP_BASE,
            scissor: [0, 0, 640, 480],
        }
    }
}

/// Shared, thread-safe context passed to all Xbox D3D8 HLE shim handlers.
pub struct D3d8Context {
    pub state: Arc<Mutex<D3d8HleState>>,
    pub bridge: Arc<Mutex<GpuBridge>>,
    pub gpu: Arc<Mutex<dyn GpuDevice>>,
}

impl D3d8Context {
    /// Creates a new [`D3d8Context`] owning a fresh [`D3d8HleState`] and [`GpuBridge`].
    pub fn new(gpu: Arc<Mutex<dyn GpuDevice>>, width: u32, height: u32) -> Self {
        Self {
            state: Arc::new(Mutex::new(D3d8HleState::new())),
            bridge: Arc::new(Mutex::new(GpuBridge::new(width, height))),
            gpu,
        }
    }

    /// Creates a new [`D3d8Context`] from pre-built shared components.
    pub fn from_parts(
        state: Arc<Mutex<D3d8HleState>>,
        bridge: Arc<Mutex<GpuBridge>>,
        gpu: Arc<Mutex<dyn GpuDevice>>,
    ) -> Self {
        Self { state, bridge, gpu }
    }
}

/// Registers all implemented Xbox D3D8 shims into `table`.
pub fn register_all(table: &mut DispatchTable, ctx: Arc<D3d8Context>) {
    device::register(table, Arc::clone(&ctx));
    resources::register(table, Arc::clone(&ctx));
    state::register(table, Arc::clone(&ctx));
    draw::register(table, Arc::clone(&ctx));
    pushbuffer::register(table, Arc::clone(&ctx));
    shaders::register(table, ctx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use b3_platform::gpu::{
        BufferId, DrawCall, PipelineDesc, PipelineId, ShaderFormatCap, ShaderId, ShaderStage,
        TextureDesc, TextureId,
    };
    use b3_runtime::{Abi, CpuContext, GuestMemory, PagePerm};

    #[derive(Default)]
    struct MockGpu {
        next_id: u64,
        invalidated_textures: Vec<TextureId>,
        clears: Vec<[f32; 4]>,
        depth_clears: Vec<(f32, u8)>,
        viewports: Vec<[f32; 6]>,
        scissors: Vec<(i32, i32, u32, u32)>,
        presents: u32,
        textures: HashMap<TextureId, TextureDesc>,
    }

    impl MockGpu {
        fn alloc_id(&mut self) -> u64 {
            self.next_id += 1;
            self.next_id
        }
    }

    impl GpuDevice for MockGpu {
        fn shader_format_cap(&self) -> ShaderFormatCap {
            ShaderFormatCap::SpirV
        }
        fn create_texture(&mut self, desc: TextureDesc) -> TextureId {
            let id = TextureId(self.alloc_id());
            self.textures.insert(id, desc);
            id
        }
        fn upload_texture_data(&mut self, _id: TextureId, _mip_level: u32, _data: &[u8]) {}
        fn destroy_texture(&mut self, id: TextureId) {
            self.invalidated_textures.push(id);
            self.textures.remove(&id);
        }
        fn create_buffer(&mut self, _size: usize) -> BufferId {
            BufferId(self.alloc_id())
        }
        fn upload_buffer_data(&mut self, _id: BufferId, _offset: usize, _data: &[u8]) {}
        fn destroy_buffer(&mut self, _id: BufferId) {}
        fn create_shader_wgsl(&mut self, _stage: ShaderStage, _wgsl_source: &str) -> ShaderId {
            ShaderId(self.alloc_id())
        }
        fn create_pipeline(&mut self, _desc: PipelineDesc) -> PipelineId {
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
            x: f32,
            y: f32,
            width: f32,
            height: f32,
            min_depth: f32,
            max_depth: f32,
        ) {
            self.viewports
                .push([x, y, width, height, min_depth, max_depth]);
        }
        fn set_scissor(&mut self, x: i32, y: i32, width: u32, height: u32) {
            self.scissors.push((x, y, width, height));
        }
        fn draw(&mut self, _call: &DrawCall) {}
        fn present(&mut self) {
            self.presents += 1;
        }
    }

    fn call_thunk(
        table: &DispatchTable,
        ctx: &mut CpuContext,
        mem: &GuestMemory,
        va: u32,
        stack_bytes: u16,
        args: &[u32],
    ) -> u32 {
        table
            .call_guest(ctx, mem, Abi::Stdcall { stack_bytes }, va, args)
            .expect("shim call succeeded")
    }

    #[test]
    fn d3d8_device_initializes_guest_pushbuffer_locks_textures_and_presents() {
        let gpu = Arc::new(Mutex::new(MockGpu::default()));
        let gpu_dyn: Arc<Mutex<dyn GpuDevice>> = gpu.clone();
        let d3d_ctx = Arc::new(D3d8Context::new(gpu_dyn, 640, 480));

        let mut table = DispatchTable::new();
        register_all(&mut table, Arc::clone(&d3d_ctx));

        // Allocate synthetic thunks for every registered D3D8 symbol we invoke.
        let va_create_device = table.alloc_synthetic_thunk("Direct3D_CreateDevice");
        let va_get_bb = table.alloc_synthetic_thunk("D3DDevice_GetBackBuffer");
        let va_get_ds = table.alloc_synthetic_thunk("D3DDevice_GetDepthStencilSurface");
        let va_set_rt = table.alloc_synthetic_thunk("D3DDevice_SetRenderTarget");
        let va_set_vp = table.alloc_synthetic_thunk("D3DDevice_SetViewport");
        let va_set_sc = table.alloc_synthetic_thunk("D3DDevice_SetScissors");
        let va_clear = table.alloc_synthetic_thunk("D3DDevice_Clear");
        let va_present = table.alloc_synthetic_thunk("D3DDevice_Present");
        let va_swap = table.alloc_synthetic_thunk("D3DDevice_Swap");

        let va_create_tex = table.alloc_synthetic_thunk("D3DDevice_CreateTexture");
        let va_lock_rect = table.alloc_synthetic_thunk("D3DTexture_LockRect");
        let va_unlock_rect = table.alloc_synthetic_thunk("D3DTexture_UnlockRect");
        let va_create_vb = table.alloc_synthetic_thunk("D3DDevice_CreateVertexBuffer");
        let va_lock_vb = table.alloc_synthetic_thunk("D3DVertexBuffer_Lock");
        let va_unlock_vb = table.alloc_synthetic_thunk("D3DVertexBuffer_Unlock");
        let va_create_ib = table.alloc_synthetic_thunk("D3DDevice_CreateIndexBuffer");
        let va_addref = table.alloc_synthetic_thunk("D3DResource_AddRef");
        let va_release = table.alloc_synthetic_thunk("D3DResource_Release");

        let va_set_tex = table.alloc_synthetic_thunk("D3DDevice_SetTexture");
        let va_set_stream = table.alloc_synthetic_thunk("D3DDevice_SetStreamSource");
        let va_set_idx = table.alloc_synthetic_thunk("D3DDevice_SetIndices");
        let va_set_rs = table.alloc_synthetic_thunk("D3DDevice_SetRenderState_Simple");
        let va_set_rs_def = table.alloc_synthetic_thunk("D3DDevice_SetRenderState_Deferred");
        let va_set_tss = table.alloc_synthetic_thunk("D3DDevice_SetTextureStageState_NotInline");
        let va_set_xf = table.alloc_synthetic_thunk("D3DDevice_SetTransform");

        // Set up guest memory stack and scratch parameter area.
        let mem = GuestMemory::new();
        let stack_base = 0x0020_0000u32;
        let scratch = 0x0030_0000u32;
        mem.set_permissions(stack_base, 0x1_0000, PagePerm::READ | PagePerm::WRITE);
        mem.set_permissions(scratch, 0x1_0000, PagePerm::READ | PagePerm::WRITE);

        let mut cpu = CpuContext::new(0, stack_base + 0x8000);

        // Write presentation parameters (640x480, A8R8G8B8 = 0x06).
        let pp_params = scratch;
        mem.write_u32(pp_params, 640).unwrap();
        mem.write_u32(pp_params + 4, 480).unwrap();
        mem.write_u32(pp_params + 8, 0x06).unwrap();

        let out_ptr = scratch + 0x100;
        let hr = call_thunk(
            &table,
            &mut cpu,
            &mem,
            va_create_device,
            24,
            &[0, 1, 0, 0, pp_params, out_ptr],
        );
        assert_eq!(hr, 0);

        let p_device = mem.read_u32(out_ptr).unwrap();
        assert_ne!(p_device, 0);

        let m_p_push = mem.read_u32(p_device).unwrap();
        let m_p_push_limit = mem.read_u32(p_device + 4).unwrap();
        assert_eq!(
            m_p_push_limit.wrapping_sub(m_p_push) as usize,
            PUSHBUFFER_RING_SIZE
        );

        {
            let st = d3d_ctx.state.lock().unwrap();
            assert_eq!(st.p_device_va, p_device);
            assert_eq!(st.push_base_va, m_p_push);
            assert_eq!(st.push_limit_va, m_p_push_limit);
            assert_eq!(st.last_consumed_push_va, m_p_push);
            assert_ne!(st.back_buffer_va, 0);
            assert_ne!(st.depth_stencil_va, 0);
        }

        // GetBackBuffer & GetDepthStencilSurface & SetRenderTarget
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_get_bb, 12, &[0, 0, out_ptr]),
            0
        );
        let bb_va = mem.read_u32(out_ptr).unwrap();
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_get_ds, 4, &[out_ptr]),
            0
        );
        let ds_va = mem.read_u32(out_ptr).unwrap();
        assert_ne!(bb_va, 0);
        assert_ne!(ds_va, 0);
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_rt, 8, &[bb_va, ds_va]),
            0
        );

        // Create a 4x4 Linear A8R8G8B8 texture (Xbox format 0x12).
        let out_tex = scratch + 0x120;
        assert_eq!(
            call_thunk(
                &table,
                &mut cpu,
                &mem,
                va_create_tex,
                28,
                &[4, 4, 1, 0, 0x12, 0, out_tex],
            ),
            0
        );
        let tex_va = mem.read_u32(out_tex).unwrap();
        assert_ne!(tex_va, 0);
        let tex_data_va = mem.read_u32(tex_va + 4).unwrap();
        assert_ne!(tex_data_va, 0);

        // LockRect, seed pixels, upload through bridge cache, then UnlockRect to invalidate.
        let locked_rect = scratch + 0x200;
        assert_eq!(
            call_thunk(
                &table,
                &mut cpu,
                &mem,
                va_lock_rect,
                20,
                &[tex_va, 0, locked_rect, 0, 0],
            ),
            0
        );
        assert_eq!(mem.read_u32(tex_va + 8).unwrap(), 1);
        let pitch = mem.read_u32(locked_rect).unwrap();
        let bits_va = mem.read_u32(locked_rect + 4).unwrap();
        assert_eq!(pitch, 16);
        assert_eq!(bits_va, tex_data_va);

        let pixel_bytes = [0xAAu8; 4 * 4 * 4];
        mem.write_bytes(bits_va, &pixel_bytes).unwrap();
        let uploaded_tex_id = {
            let mut bridge = d3d_ctx.bridge.lock().unwrap();
            let mut g = d3d_ctx.gpu.lock().unwrap();
            bridge
                .upload_or_get_guest_texture(
                    &mut *g,
                    tex_data_va,
                    4,
                    4,
                    b3_gpu_bridge::XboxTexFormat::LinearA8R8G8B8,
                    &pixel_bytes,
                    None,
                )
                .unwrap()
        };
        assert_eq!(d3d_ctx.bridge.lock().unwrap().cached_texture_count(), 1);

        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_unlock_rect, 8, &[tex_va, 0]),
            0
        );
        assert_eq!(mem.read_u32(tex_va + 8).unwrap(), 0);
        // UnlockRect MUST invalidate the guest range in GpuBridge.
        assert_eq!(d3d_ctx.bridge.lock().unwrap().cached_texture_count(), 0);
        assert_eq!(
            gpu.lock().unwrap().invalidated_textures,
            vec![uploaded_tex_id]
        );

        // Create, lock, and unlock vertex buffer; create index buffer.
        let out_vb = scratch + 0x140;
        assert_eq!(
            call_thunk(
                &table,
                &mut cpu,
                &mem,
                va_create_vb,
                20,
                &[128, 0, 0x0002, 0, out_vb],
            ),
            0
        );
        let vb_va = mem.read_u32(out_vb).unwrap();
        let out_vb_ptr = scratch + 0x160;
        assert_eq!(
            call_thunk(
                &table,
                &mut cpu,
                &mem,
                va_lock_vb,
                20,
                &[vb_va, 16, 32, out_vb_ptr, 0],
            ),
            0
        );
        let vb_data_va = mem.read_u32(vb_va + 4).unwrap();
        assert_eq!(mem.read_u32(out_vb_ptr).unwrap(), vb_data_va + 16);
        assert_eq!(mem.read_u32(vb_va + 8).unwrap(), 1);
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_unlock_vb, 4, &[vb_va]),
            0
        );
        assert_eq!(mem.read_u32(vb_va + 8).unwrap(), 0);

        let out_ib = scratch + 0x180;
        assert_eq!(
            call_thunk(
                &table,
                &mut cpu,
                &mem,
                va_create_ib,
                20,
                &[64, 0, 101, 0, out_ib],
            ),
            0
        );
        let ib_va = mem.read_u32(out_ib).unwrap();

        // AddRef / Release update both state map and guest D3DResource.Common.
        assert_eq!(call_thunk(&table, &mut cpu, &mem, va_addref, 4, &[tex_va]), 2);
        assert_eq!(mem.read_u32(tex_va).unwrap(), 2);
        assert_eq!(call_thunk(&table, &mut cpu, &mem, va_release, 4, &[tex_va]), 1);
        assert_eq!(mem.read_u32(tex_va).unwrap(), 1);

        // State setters.
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_tex, 8, &[0, tex_va]),
            0
        );
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_stream, 12, &[0, vb_va, 32]),
            0
        );
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_idx, 8, &[ib_va, 7]),
            0
        );
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_rs, 8, &[14, 1]),
            0
        );
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_rs_def, 8, &[27, 1]),
            0
        );
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_tss, 12, &[1, 4, 2]),
            0
        );

        let mat_va = scratch + 0x300;
        let mut mat = [0.0f32; 16];
        mat[0] = 2.0;
        mat[5] = 3.0;
        mat[10] = 4.0;
        mat[15] = 1.0;
        for (i, &val) in mat.iter().enumerate() {
            mem.write_f32(mat_va + (i as u32) * 4, val).unwrap();
        }
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_xf, 8, &[1, mat_va]),
            0
        );

        // Viewport & Scissors
        let vp_va = scratch + 0x400;
        mem.write_u32(vp_va, 10).unwrap();
        mem.write_u32(vp_va + 4, 20).unwrap();
        mem.write_u32(vp_va + 8, 320).unwrap();
        mem.write_u32(vp_va + 12, 240).unwrap();
        mem.write_f32(vp_va + 16, 0.1).unwrap();
        mem.write_f32(vp_va + 20, 0.9).unwrap();
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_vp, 4, &[vp_va]),
            0
        );

        let sc_va = scratch + 0x440;
        mem.write_u32(sc_va, 4).unwrap();
        mem.write_u32(sc_va + 4, 8).unwrap();
        mem.write_u32(sc_va + 8, 104).unwrap();
        mem.write_u32(sc_va + 12, 68).unwrap();
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_sc, 12, &[1, 0, sc_va]),
            0
        );

        // Clear, Present, Swap.
        let z_bits = 0.5f32.to_bits();
        assert_eq!(
            call_thunk(
                &table,
                &mut cpu,
                &mem,
                va_clear,
                24,
                &[0, 0, 0x7, 0xFF80_4020, z_bits, 3],
            ),
            0
        );
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_present, 16, &[0, 0, 0, 0]),
            0
        );
        assert_eq!(call_thunk(&table, &mut cpu, &mem, va_swap, 4, &[0]), 0);

        {
            let st = d3d_ctx.state.lock().unwrap();
            assert_eq!(st.bound_textures[0], tex_va);
            assert_eq!(st.vertex_streams[0], (vb_va, 32));
            assert_eq!(st.indices_va, ib_va);
            assert_eq!(st.indices_base, 7);
            assert_eq!(st.render_states[14], 1);
            assert_eq!(st.render_states[27], 1);
            assert_eq!(st.tex_stage_states[1][4], 2);
            assert_eq!(st.transforms[1], mat);
            assert_eq!(st.viewport, [10.0, 20.0, 320.0, 240.0, 0.1, 0.9]);
            assert_eq!(st.frame_count, 2);
        }
        {
            let g = gpu.lock().unwrap();
            assert_eq!(g.clears.len(), 1);
            assert_eq!(g.depth_clears, vec![(0.5, 3)]);
            assert_eq!(g.viewports, vec![[10.0, 20.0, 320.0, 240.0, 0.1, 0.9]]);
            assert_eq!(g.scissors, vec![(4, 8, 100, 60)]);
            assert_eq!(g.presents, 2);
        }
    }
}
