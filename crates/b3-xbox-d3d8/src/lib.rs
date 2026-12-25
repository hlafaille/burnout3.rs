//! `b3-xbox-d3d8` — Xbox D3D8 (DirectX-8-on-Xbox) driver shim over `b3-gpu-bridge`.

pub mod device;
pub mod draw;
mod material;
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
    pub render_target_va: u32,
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
    pub(crate) ps_constants_written: u16,
    pub(crate) materials: material::MaterialCache,
    pub(crate) texture_bytes: Vec<u8>,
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
            render_target_va: 0,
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
            ps_constants_written: 0,
            materials: Default::default(),
            texture_bytes: Vec::new(),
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
        BufferId, ColorTarget, DrawCall, PipelineDesc, PipelineId, ShaderFormatCap, ShaderId,
        ShaderStage, TextureDesc, TextureId,
    };
    use b3_runtime::{Abi, CpuContext, GuestMemory, PagePerm};

    #[derive(Default)]
    struct MockGpu {
        next_id: u64,
        invalidated_textures: Vec<TextureId>,
        targets: Vec<Option<ColorTarget>>,
        draws: Vec<DrawCall>,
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
        fn set_render_target(&mut self, target: Option<ColorTarget>) {
            self.targets.push(target);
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
        fn draw(&mut self, call: &DrawCall) {
            self.draws.push(call.clone());
        }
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
    fn xdk_pixel_constants_use_register_arguments_and_per_stage_mapping() {
        let ctx = Arc::new(D3d8Context::new(
            Arc::new(Mutex::new(MockGpu::default())),
            640,
            480,
        ));
        let mut table = DispatchTable::new();
        register_all(&mut table, ctx.clone());
        let write = table.alloc_synthetic_thunk("D3DDevice_SetPixelShaderConstant_xdk");
        let mem = GuestMemory::new();
        let def = 0x0020_0000;
        let data = def + 0x100;
        mem.set_permissions(def, 0x10000, PagePerm::READ | PagePerm::WRITE);
        let mut cpu = CpuContext::new(0, 0x0020_8000);
        let initial_sp = cpu.esp;
        let values = [1., 0.9, 0.8, 0.1, 1., 1., 0.65, 0.25];
        for (i, v) in values.into_iter().enumerate() {
            mem.write_f32(data + i as u32 * 4, v).unwrap();
        }
        cpu.ecx = 14;
        cpu.eax = 2;
        call_thunk(&table, &mut cpu, &mem, write, 4, &[data]);
        assert_eq!(cpu.esp, initial_sp);
        // ps c14 in C0 of stage 0, c15 in C0 of stage 1 and in final C1.
        mem.write_u32(def + 0xe4, 0xfe).unwrap();
        mem.write_u32(def + 0xec, 0xfe).unwrap();
        mem.write_u32(def + 0x48, 0xFF80_0040).unwrap();
        let state = ctx.state.lock().unwrap();
        assert_eq!(state.ps_constants_written, 0xc000);
        let pixel = crate::shaders::PixelProgram::read(&mem, def).unwrap();
        let constants = pixel.constants(&state);
        assert_eq!(constants[0], [1., 0.9, 0.8, 0.1]);
        assert_eq!(constants[2], [1., 1., 0.65, 0.25]);
        assert_eq!(constants[1], [128. / 255., 0., 64. / 255., 1.]);
        assert_eq!(constants[16], constants[0]);
        assert_eq!(constants[17], constants[2]);
        drop(state);
        // A following shader can have a literal with the same mapping
        // nibble as c15. A previous draw must not override that literal.
        let set = table.alloc_synthetic_thunk("D3DDevice_SetPixelShader");
        mem.write_u32(def + 0xb0, 0x8080_8080).unwrap();
        let ps = def + 0x200;
        mem.write_u32(ps + 8, def).unwrap();
        call_thunk(&table, &mut cpu, &mem, set, 4, &[ps]);
        let pixel = crate::shaders::PixelProgram::read(&mem, def).unwrap();
        assert_eq!(
            pixel.constants(&ctx.state.lock().unwrap())[17],
            [128. / 255.; 4]
        );
    }

    #[test]
    fn rendered_sky_can_be_sampled_without_cpu_readable_pixels() {
        let gpu = Arc::new(Mutex::new(MockGpu::default()));
        let ctx = Arc::new(D3d8Context::new(gpu.clone(), 640, 480));
        let mut table = DispatchTable::new();
        register_all(&mut table, ctx.clone());
        let set = table.alloc_synthetic_thunk("D3DDevice_SetRenderTarget");
        let draw = table.alloc_synthetic_thunk("D3DDevice_DrawVerticesUP");
        let mem = GuestMemory::new();
        let mut cpu = CpuContext::new(0, 0x0020_8000);
        mem.set_permissions(0x0020_0000, 0x10000, PagePerm::READ | PagePerm::WRITE);
        let (surface, texture, back) = (0x0020_0100, 0x0020_0200, 0x0020_0300);
        let pixels = 0x030C_5000;
        mem.set_permissions(pixels, 64 * 32 * 4, PagePerm::NONE);
        for (addr, common) in [(surface, 0x0005_0001), (texture, 0x0004_0001)] {
            mem.write_u32(addr, common).unwrap();
            mem.write_u32(addr + 4, pixels).unwrap();
            mem.write_u32(addr + 12, 0x0561_062D).unwrap();
        }
        call_thunk(&table, &mut cpu, &mem, set, 8, &[surface, 0]);
        call_thunk(&table, &mut cpu, &mem, set, 8, &[back, 0]);
        ctx.state.lock().unwrap().bound_textures[0] = texture;
        for stride in [20, 24] {
            call_thunk(
                &table,
                &mut cpu,
                &mem,
                draw,
                16,
                &[5, 3, 0x0020_1000, stride],
            );
        }
        let gpu = gpu.lock().unwrap();
        let sky = gpu.targets[0].unwrap().texture;
        assert_eq!(gpu.draws.len(), 2);
        for call in &gpu.draws {
            assert_eq!(call.textures, [sky]);
        }
    }

    #[test]
    fn switching_cube_faces_and_restoring_the_scene_preserves_the_back_buffer() {
        let gpu = Arc::new(Mutex::new(MockGpu::default()));
        let ctx = Arc::new(D3d8Context::new(gpu.clone(), 640, 480));
        let mut table = DispatchTable::new();
        register_all(&mut table, ctx.clone());
        let create = table.alloc_synthetic_thunk("Direct3D_CreateDevice");
        let set = table.alloc_synthetic_thunk("D3DDevice_SetRenderTarget");
        let get = table.alloc_synthetic_thunk("D3DDevice_GetBackBuffer");
        let clear = table.alloc_synthetic_thunk("D3DDevice_Clear");
        let mem = GuestMemory::new();
        let mut cpu = CpuContext::new(0, 0x0020_8000);
        mem.set_permissions(0x0020_0000, 0x10000, PagePerm::READ | PagePerm::WRITE);
        let out = 0x0020_0100;
        call_thunk(&table, &mut cpu, &mem, create, 24, &[0, 1, 0, 0, 0, out]);
        let dev = mem.read_u32(out).unwrap();
        let bb = mem.read_u32(dev + 0x1A04).unwrap();
        let ds = mem.read_u32(dev + 0x1A08).unwrap();
        let first = 0x0020_0200;
        let second = first + 0x30;
        let scene = second + 0x30;
        let cube = scene + 0x30;
        mem.write_u32(cube, 0x0104_0001).unwrap();
        mem.write_u32(cube + 4, 0x030C_5000).unwrap();
        mem.write_u32(cube + 12, 0x0771_062D).unwrap();
        for surface in [first, second] {
            mem.write_u32(surface + 20, cube).unwrap();
        }
        for (rt, data) in [
            (first, 0x030C_5000),
            (second, 0x030D_5000),
            (scene, 0x02F3_0000),
        ] {
            mem.write_u32(rt, 0x0005_0001).unwrap();
            mem.write_u32(rt + 4, data).unwrap();
            mem.write_u32(rt + 12, 0x0771_062D).unwrap();
        }
        mem.write_u32(scene + 12, 0x0001_1229).unwrap();
        mem.write_u32(scene + 16, 0x271D_F27F).unwrap();
        for rt in [first, second, first] {
            call_thunk(&table, &mut cpu, &mem, set, 8, &[rt, ds]);
            assert_eq!(mem.read_u32(dev + 0x1A04).unwrap(), rt);
            assert_eq!(mem.read_u32(dev + 0x1A08).unwrap(), ds);
            assert_eq!(ctx.state.lock().unwrap().render_target_va, rt);
        }
        call_thunk(&table, &mut cpu, &mem, set, 8, &[0, 0]);
        assert_eq!(mem.read_u32(dev + 0x1A04).unwrap(), first);
        assert_eq!(mem.read_u32(dev + 0x1A08).unwrap(), 0);
        assert_eq!(ctx.state.lock().unwrap().depth_stencil_va, 0);
        call_thunk(&table, &mut cpu, &mem, get, 12, &[0, 0, out]);
        assert_eq!(mem.read_u32(out).unwrap(), bb);
        call_thunk(&table, &mut cpu, &mem, set, 8, &[scene, ds]);
        assert_eq!(mem.read_u32(dev + 0x1A04).unwrap(), scene);
        assert_eq!(mem.read_u32(dev + 0x1A14).unwrap(), bb);
        call_thunk(
            &table,
            &mut cpu,
            &mem,
            clear,
            24,
            &[0, 0, 3, 0, 1.0f32.to_bits(), 0],
        );
        call_thunk(&table, &mut cpu, &mem, set, 8, &[bb, ds]);
        let gpu = gpu.lock().unwrap();
        assert!(gpu.clears.is_empty());
        assert_eq!(gpu.depth_clears, [(1.0, 0)]);
        assert_eq!(gpu.targets.len(), 5);
        assert_ne!(gpu.targets[0], gpu.targets[1]);
        assert_eq!(gpu.targets[0], gpu.targets[2]);
        let scene = gpu.textures[&gpu.targets[3].unwrap().texture];
        assert_eq!((scene.width, scene.height), (640, 480));
        assert_eq!(gpu.targets[4], None);
        let first = gpu.targets[0].unwrap();
        let second = gpu.targets[1].unwrap();
        assert_eq!(first.texture, second.texture);
        assert_eq!((first.layer, second.layer), (0, 1));
        let face = gpu.textures[&first.texture];
        assert_eq!(face.format, b3_platform::TextureFormat::DisplayCube);
        assert_eq!((face.width, face.height), (128, 128));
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
        let va_set_palette = table.alloc_synthetic_thunk("D3DDevice_SetPalette");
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

        // A palette change must consume the previous packet before the
        // next indexed texture can bind a different set of colors.
        mem.write_u32(m_p_push, 0).unwrap();
        mem.write_u32(p_device, m_p_push + 4).unwrap();
        let palette = scratch + 0x800;
        assert_eq!(
            call_thunk(&table, &mut cpu, &mem, va_set_palette, 8, &[0, palette]),
            0
        );
        {
            let st = d3d_ctx.state.lock().unwrap();
            assert_eq!(st.last_consumed_push_va, m_p_push + 4);
            assert_eq!(st.bound_palettes[0], palette);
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
                &[0, 0, 0xF3, 0xFF80_4020, z_bits, 3],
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
