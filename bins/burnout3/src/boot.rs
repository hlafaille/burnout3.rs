//! Boot bring-up and XBE execution harness for `burnout3`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use b3_gpu_bridge::encoder::{GpuBridge, RenderStateKey};
use b3_platform::{
    AudioSink, BlendFactor, BufferId, ColorTarget, CompareOp, CullMode, DrawCall, GamepadState,
    GpuDevice, InputSource, PipelineDesc, PipelineId, PlatformBackend, PrimitiveTopology,
    ShaderFormatCap, ShaderId, ShaderStage, TextureDesc, TextureId,
};
use b3_platform_headless::HeadlessBackend;
use b3_platform_sdl3::{Sdl3Backend, Sdl3Config};
use b3_runtime::{
    CpuContext, DispatchTable, ExecTrap, GuestMemory, PagePerm, SymbolManifest, TrapReport,
};
use b3_rw_shim::driver_xbox::RwDriverState;
use b3_rw_shim::pipe_xbox::PipeXboxContext;
use b3_xbe::XbeImage;
use b3_xbox_d3d8::D3d8Context;
use b3_xbox_kernel::threads::init_guest_thread_tib_and_tls;
use b3_xbox_kernel::timers_av_rtl::register_offline_network_stubs;
use b3_xbox_kernel::{XboxKernelState, map_xbe_into_guest};
use b3_xiso::VirtualFileSystem;

/// Base virtual address of the guest main thread stack (1 MiB region).
pub const MAIN_STACK_BASE: u32 = 0x7000_0000;

/// Size of the guest main thread stack in bytes (1 MiB).
pub const MAIN_STACK_SIZE: usize = 0x0010_0000;

/// Initial 16-byte-aligned stack pointer near the top of the main thread stack.
pub const MAIN_STACK_TOP: u32 = 0x700F_FFF0;

/// Default output path for structured JSON trap diagnostics.
pub const DEFAULT_TRAP_REPORT_PATH: &str = "target/trap-reports/last_trap.json";

/// Default framebuffer width used during boot bring-up.
const DEFAULT_FRAMEBUFFER_WIDTH: u32 = 640;

/// Default framebuffer height used during boot bring-up.
const DEFAULT_FRAMEBUFFER_HEIGHT: u32 = 480;

/// Runtime configuration controlling how [`run_xbe_image`] boots an XBE image.
#[derive(Clone, Debug)]
pub struct BootConfig {
    pub iso_path: Option<PathBuf>,
    pub headless: bool,
    pub max_steps: Option<u64>,
    pub stop_on_trap: bool,
    pub trace_shims: bool,
    pub trap_report_path: PathBuf,
}

impl Default for BootConfig {
    fn default() -> Self {
        Self {
            iso_path: None,
            headless: true,
            max_steps: None,
            stop_on_trap: true,
            trace_shims: false,
            trap_report_path: PathBuf::from(DEFAULT_TRAP_REPORT_PATH),
        }
    }
}

struct SharedBackendGpu {
    backend: Arc<Mutex<dyn PlatformBackend>>,
}

impl GpuDevice for SharedBackendGpu {
    fn shader_format_cap(&self) -> ShaderFormatCap {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu()
            .shader_format_cap()
    }

    fn create_texture(&mut self, desc: TextureDesc) -> TextureId {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .create_texture(desc)
    }

    fn upload_texture_data(&mut self, id: TextureId, mip_level: u32, data: &[u8]) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .upload_texture_data(id, mip_level, data);
    }

    fn destroy_texture(&mut self, id: TextureId) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .destroy_texture(id);
    }

    fn create_buffer(&mut self, size: usize) -> BufferId {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .create_buffer(size)
    }

    fn upload_buffer_data(&mut self, id: BufferId, offset: usize, data: &[u8]) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .upload_buffer_data(id, offset, data);
    }

    fn destroy_buffer(&mut self, id: BufferId) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .destroy_buffer(id);
    }

    fn create_shader_wgsl(&mut self, stage: ShaderStage, wgsl_source: &str) -> ShaderId {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .create_shader_wgsl(stage, wgsl_source)
    }

    fn create_pipeline(&mut self, desc: PipelineDesc) -> PipelineId {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .create_pipeline(desc)
    }

    fn set_render_target(&mut self, target: Option<ColorTarget>) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .set_render_target(target);
    }

    fn clear_color(&mut self, rgba: [f32; 4]) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .clear_color(rgba);
    }

    fn clear_depth_stencil(&mut self, depth: f32, stencil: u8) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .clear_depth_stencil(depth, stencil);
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
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .set_viewport(x, y, width, height, min_depth, max_depth);
    }

    fn set_scissor(&mut self, x: i32, y: i32, width: u32, height: u32) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .set_scissor(x, y, width, height);
    }

    fn draw(&mut self, call: &DrawCall) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .draw(call);
    }

    fn present(&mut self) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .gpu_mut()
            .present();
    }
}

struct SharedBackendAudio {
    backend: Arc<Mutex<dyn PlatformBackend>>,
}

impl AudioSink for SharedBackendAudio {
    fn push_stereo_f32(&self, samples: &[f32]) {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .audio()
            .push_stereo_f32(samples);
    }
}

struct SharedBackendInput {
    backend: Arc<Mutex<dyn PlatformBackend>>,
}

impl InputSource for SharedBackendInput {
    fn poll_gamepad(&self, port: u8) -> Option<GamepadState> {
        self.backend
            .lock()
            .expect("platform backend mutex poisoned")
            .input()
            .poll_gamepad(port)
    }
}

fn default_render_state_key() -> RenderStateKey {
    RenderStateKey {
        cull: CullMode::Back,
        depth_test: true,
        depth_write: true,
        depth_op: CompareOp::LessEqual,
        blend_enabled: false,
        src_blend: BlendFactor::One,
        dst_blend: BlendFactor::Zero,
        topology: PrimitiveTopology::TriangleList,
    }
}

fn create_platform_backend(cfg: &BootConfig) -> Result<Arc<Mutex<dyn PlatformBackend>>, ExecTrap> {
    if cfg.headless {
        Ok(Arc::new(Mutex::new(HeadlessBackend::new(
            DEFAULT_FRAMEBUFFER_WIDTH,
            DEFAULT_FRAMEBUFFER_HEIGHT,
        ))))
    } else {
        let sdl_cfg = Sdl3Config {
            width: DEFAULT_FRAMEBUFFER_WIDTH,
            height: DEFAULT_FRAMEBUFFER_HEIGHT,
            ..Sdl3Config::default()
        };
        let backend = Sdl3Backend::new(sdl_cfg).map_err(|err| {
            ExecTrap::UnimplementedShim(TrapReport {
                symbol_key: "platform::Sdl3Backend::new".to_owned(),
                module: "platform".to_owned(),
                target_va: 0,
                caller_va: 0,
                eax: 0,
                ecx: 0,
                edx: 0,
                esp: MAIN_STACK_TOP,
                stack_args: Vec::new(),
                stack_arg_strings: Vec::new(),
                reason: err.to_string(),
            })
        })?;
        Ok(Arc::new(Mutex::new(backend)))
    }
}

fn write_trap_report_json(report: &TrapReport, path: &Path) {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    let _ = report.write_json(path);
}

/// Maps `xbe` into a fresh guest memory arena, wires kernel/Xbox/RenderWare shims,
/// initializes the main thread stack and TIB/TLS, binds `manifest` (if provided),
/// invokes `register_lifted`, and dispatches execution at `xbe.entry_point_va()`.
///
/// On [`ExecTrap::UnimplementedShim`], writes a structured JSON [`TrapReport`] to
/// `cfg.trap_report_path`.
pub fn run_xbe_image(
    xbe: &XbeImage,
    vfs: Arc<VirtualFileSystem>,
    manifest: Option<&SymbolManifest>,
    cfg: &BootConfig,
    register_lifted: impl FnOnce(&mut DispatchTable),
) -> Result<(), ExecTrap> {
    let mem = GuestMemory::new();
    let mut dispatch = DispatchTable::new();
    let kernel = Arc::new(XboxKernelState::new(vfs));

    // Register kernel ordinal shims first so `map_xbe_into_guest` can bind thunk slots to them.
    b3_xbox_kernel::register_all(&mut dispatch, Arc::clone(&kernel));

    map_xbe_into_guest(&mem, xbe, &kernel, &mut dispatch).map_err(|err| {
        ExecTrap::UnimplementedShim(TrapReport {
            symbol_key: "kernel::map_xbe_into_guest".to_owned(),
            module: "xboxkrnl".to_owned(),
            target_va: xbe.entry_point_va(),
            caller_va: 0,
            eax: 0,
            ecx: 0,
            edx: 0,
            esp: MAIN_STACK_TOP,
            stack_args: Vec::new(),
            stack_arg_strings: Vec::new(),
            reason: err.to_string(),
        })
    })?;

    // Set up the main thread stack and CPU context.
    mem.set_permissions(
        MAIN_STACK_BASE,
        MAIN_STACK_SIZE,
        PagePerm::READ | PagePerm::WRITE,
    );
    let mut ctx = CpuContext::new(xbe.entry_point_va(), MAIN_STACK_TOP);

    // Initialize main thread KPCR/TIB, KTHREAD, and TLS block.
    let (tls_zero_size, tls_index_va) = match xbe.tls() {
        Some(tls) => (tls.zero_fill_size, tls.index_va),
        None => (0, 0),
    };
    init_guest_thread_tib_and_tls(&mem, &kernel, &mut ctx, tls_zero_size, tls_index_va);

    // Create the platform backend (headless or SDL3) and share it across shims.
    let backend = create_platform_backend(cfg)?;
    let gpu: Arc<Mutex<dyn GpuDevice>> = Arc::new(Mutex::new(SharedBackendGpu {
        backend: Arc::clone(&backend),
    }));
    let audio: Arc<dyn AudioSink> = Arc::new(SharedBackendAudio {
        backend: Arc::clone(&backend),
    });
    let input: Arc<dyn InputSource> = Arc::new(SharedBackendInput {
        backend: Arc::clone(&backend),
    });

    let bridge = Arc::new(Mutex::new(GpuBridge::new(
        DEFAULT_FRAMEBUFFER_WIDTH,
        DEFAULT_FRAMEBUFFER_HEIGHT,
    )));
    let d3d8_ctx = Arc::new(D3d8Context::from_parts(
        Arc::new(Mutex::new(b3_xbox_d3d8::D3d8HleState::new())),
        Arc::clone(&bridge),
        Arc::clone(&gpu),
    ));
    let rw_driver_state = Arc::new(Mutex::new(RwDriverState::new()));
    let pipe_ctx = Arc::new(PipeXboxContext::new(
        bridge,
        gpu,
        default_render_state_key(),
    ));

    // Register Xbox and RenderWare shim subsystems.
    b3_xbox_xpp::register_all(&mut dispatch, input);
    b3_xbox_xmv::register_stage1_stubs(&mut dispatch);
    b3_xbox_d3d8::register_all(&mut dispatch, d3d8_ctx);
    let dsound_state = b3_xbox_dsound::register_all(&mut dispatch, audio);
    b3_rw_shim::driver_xbox::register_core(&mut dispatch, rw_driver_state);
    b3_rw_shim::pipe_xbox::register_all(&mut dispatch, pipe_ctx);

    // Bind manifest symbols and offline XOnline/XNet stubs first so explicit
    // lifted/native overrides registered below always win.
    if let Some(m) = manifest {
        register_offline_network_stubs(&mut dispatch, m);
        dispatch.bind_manifest(m);
    }

    // Register lifted/recompiled guest code and verified VA overrides.
    register_lifted(&mut dispatch);

    if cfg.trace_shims {
        eprintln!(
            "burnout3: dispatching entry point {:#010x} (headless={}, stop_on_trap={}, max_steps={:?})",
            xbe.entry_point_va(),
            cfg.headless,
            cfg.stop_on_trap,
            cfg.max_steps
        );
    }

    let mut result = dispatch.call(&mut ctx, &mem, xbe.entry_point_va());
    if result.is_ok() {
        // Xbox bootstrap entries (e.g. 0x001D2807) spawn WinMainCRTStartup via
        // PsCreateSystemThreadEx and return immediately. Wait for the first
        // spawned guest thread (WinMainCRTStartup) rather than blocking forever
        // on long-lived background worker threads once the main thread exits/traps.
        let main_jh = {
            let mut guard = kernel.spawned_threads.lock().unwrap();
            if guard.is_empty() {
                None
            } else {
                Some(guard.remove(0))
            }
        };
        if let Some(jh) = main_jh {
            if cfg.headless {
                let _ = jh.join();
            } else {
                let audio_anchor = std::time::Instant::now();
                let mut frames_pushed: u64 = 0;
                const PREBUFFER_FRAMES: u64 = 2_400; // 50 ms cushion at 48 kHz
                const MAX_CHUNK_FRAMES: u64 = 4_800; // 100 ms cap after stalls
                while !jh.is_finished() {
                    let control = backend
                        .lock()
                        .expect("platform backend mutex poisoned")
                        .window_mut()
                        .poll_events();
                    if control == b3_platform::WindowControl::Quit {
                        std::process::exit(0);
                    }
                    let target_frames =
                        (audio_anchor.elapsed().as_secs_f64() * 48_000.0) as u64 + PREBUFFER_FRAMES;
                    if target_frames > frames_pushed {
                        let to_mix = (target_frames - frames_pushed).min(MAX_CHUNK_FRAMES) as usize;
                        let (mix_buf, sink) = dsound_state.lock().unwrap().mix_frames(to_mix);
                        sink.push_stereo_f32(&mix_buf);
                        frames_pushed = target_frames;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(8));
                }
                let _ = jh.join();
            }
        }
        if let Some(trap) = kernel.last_thread_trap.lock().unwrap().take() {
            result = Err(trap);
        }
    }
    if let Err(ExecTrap::UnimplementedShim(ref report)) = result {
        write_trap_report_json(report, &cfg.trap_report_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::{Abi, DefaultMode, SymbolDef};
    use b3_xbe::{RETAIL_ENTRY_XOR, RETAIL_THUNK_XOR, XBE_MAGIC};

    const TEST_TEXT_VA: u32 = 0x001D_0000;
    const TEST_ENTRY_VA: u32 = TEST_TEXT_VA + 0x10;
    const TEST_RDATA_VA: u32 = 0x001E_0000;
    const TEST_D3D_CREATE_DEVICE_VA: u32 = TEST_TEXT_VA + 0x80;
    const TEST_SCRATCH_VA: u32 = 0x001F_0000;

    fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn build_boot_test_xbe(ordinals: &[u16]) -> XbeImage {
        const BASE_ADDR: u32 = 0x0001_0000;
        const SIZE_OF_HEADERS: u32 = 0x1000;
        const SECTION_HEADERS_VA: u32 = BASE_ADDR + 0x0200;
        const SECTION_NAME_TEXT_VA: u32 = BASE_ADDR + 0x0280;
        const SECTION_NAME_RDATA_VA: u32 = BASE_ADDR + 0x0290;
        const SECTION_NAME_DATA_VA: u32 = BASE_ADDR + 0x02A0;

        const TEXT_VSIZE: u32 = 0x1000;
        const TEXT_RAW_ADDR: u32 = 0x1000;
        const TEXT_RAW_SIZE: u32 = 0x0100;

        const RDATA_VSIZE: u32 = 0x1000;
        const RDATA_RAW_ADDR: u32 = 0x1100;
        const RDATA_RAW_SIZE: u32 = 0x0100;

        const DATA_VA: u32 = TEST_SCRATCH_VA;
        const DATA_VSIZE: u32 = 0x2000;
        const DATA_RAW_ADDR: u32 = 0x1200;
        const DATA_RAW_SIZE: u32 = 0x0100;

        let mut raw = vec![0u8; (DATA_RAW_ADDR + DATA_RAW_SIZE) as usize];
        raw[0..4].copy_from_slice(XBE_MAGIC);
        put_u32(&mut raw, 0x104, BASE_ADDR);
        put_u32(&mut raw, 0x108, SIZE_OF_HEADERS);
        put_u32(&mut raw, 0x10C, DATA_VA - BASE_ADDR + DATA_VSIZE);
        put_u32(&mut raw, 0x118, 0);
        put_u32(&mut raw, 0x11C, 3);
        put_u32(&mut raw, 0x120, SECTION_HEADERS_VA);
        put_u32(&mut raw, 0x128, TEST_ENTRY_VA ^ RETAIL_ENTRY_XOR);
        put_u32(&mut raw, 0x12C, 0);
        put_u32(&mut raw, 0x158, TEST_RDATA_VA ^ RETAIL_THUNK_XOR);

        let name_text = (SECTION_NAME_TEXT_VA - BASE_ADDR) as usize;
        raw[name_text..name_text + 6].copy_from_slice(b".text\0");
        let name_rdata = (SECTION_NAME_RDATA_VA - BASE_ADDR) as usize;
        raw[name_rdata..name_rdata + 7].copy_from_slice(b".rdata\0");
        let name_data = (SECTION_NAME_DATA_VA - BASE_ADDR) as usize;
        raw[name_data..name_data + 6].copy_from_slice(b".data\0");

        let sh0 = (SECTION_HEADERS_VA - BASE_ADDR) as usize;
        put_u32(&mut raw, sh0, 0x0000_0004); // executable
        put_u32(&mut raw, sh0 + 0x04, TEST_TEXT_VA);
        put_u32(&mut raw, sh0 + 0x08, TEXT_VSIZE);
        put_u32(&mut raw, sh0 + 0x0C, TEXT_RAW_ADDR);
        put_u32(&mut raw, sh0 + 0x10, TEXT_RAW_SIZE);
        put_u32(&mut raw, sh0 + 0x14, SECTION_NAME_TEXT_VA);

        let sh1 = sh0 + 56;
        put_u32(&mut raw, sh1, 0x0000_0000); // read-only
        put_u32(&mut raw, sh1 + 0x04, TEST_RDATA_VA);
        put_u32(&mut raw, sh1 + 0x08, RDATA_VSIZE);
        put_u32(&mut raw, sh1 + 0x0C, RDATA_RAW_ADDR);
        put_u32(&mut raw, sh1 + 0x10, RDATA_RAW_SIZE);
        put_u32(&mut raw, sh1 + 0x14, SECTION_NAME_RDATA_VA);

        let sh2 = sh1 + 56;
        put_u32(&mut raw, sh2, 0x0000_0001); // writable
        put_u32(&mut raw, sh2 + 0x04, DATA_VA);
        put_u32(&mut raw, sh2 + 0x08, DATA_VSIZE);
        put_u32(&mut raw, sh2 + 0x0C, DATA_RAW_ADDR);
        put_u32(&mut raw, sh2 + 0x10, DATA_RAW_SIZE);
        put_u32(&mut raw, sh2 + 0x14, SECTION_NAME_DATA_VA);

        raw[(TEXT_RAW_ADDR + 0x10) as usize..(TEXT_RAW_ADDR + 0x14) as usize]
            .copy_from_slice(&[0x55, 0x8B, 0xEC, 0xC3]);

        for (i, &ord) in ordinals.iter().enumerate() {
            put_u32(
                &mut raw,
                RDATA_RAW_ADDR as usize + i * 4,
                0x8000_0000 | u32::from(ord),
            );
        }
        put_u32(&mut raw, RDATA_RAW_ADDR as usize + ordinals.len() * 4, 0);

        XbeImage::parse(raw).expect("valid synthetic XBE")
    }

    fn lifted_entry_fn(
        ctx: &mut CpuContext,
        mem: &GuestMemory,
        dispatch: &DispatchTable,
    ) -> Result<(), ExecTrap> {
        // Thunk slot 0 = RtlInitializeCriticalSection (ordinal 291).
        let thunk_rtl_init_cs = mem.read_u32(TEST_RDATA_VA)?;
        // Thunk slot 1 = NtCreateFile (ordinal 187).
        let thunk_nt_create_file = mem.read_u32(TEST_RDATA_VA + 4)?;

        // 1. Initialize a guest critical section.
        let cs_va = TEST_SCRATCH_VA;
        dispatch.call_guest(
            ctx,
            mem,
            Abi::Stdcall { stack_bytes: 4 },
            thunk_rtl_init_cs,
            &[cs_va],
        )?;

        // 2. Call NtCreateFile with a minimal OBJECT_ATTRIBUTES pointing to `\??\D:\missing.bin`.
        let path_bytes = br"\??\D:\missing.bin";
        let path_va = TEST_SCRATCH_VA + 0x100;
        mem.write_bytes(path_va, path_bytes)?;

        let ansi_va = TEST_SCRATCH_VA + 0x140;
        mem.write_u16(ansi_va, path_bytes.len() as u16)?;
        mem.write_u16(ansi_va + 2, path_bytes.len() as u16)?;
        mem.write_u32(ansi_va + 4, path_va)?;

        let obj_attr_va = TEST_SCRATCH_VA + 0x160;
        mem.write_u32(obj_attr_va, 24)?; // Length
        mem.write_u32(obj_attr_va + 4, 0)?; // RootDirectory
        mem.write_u32(obj_attr_va + 8, ansi_va)?; // ObjectName
        mem.write_u32(obj_attr_va + 12, 0x40)?; // Attributes

        let handle_out_va = TEST_SCRATCH_VA + 0x180;
        let iosb_va = TEST_SCRATCH_VA + 0x190;
        let _status = dispatch.call_guest(
            ctx,
            mem,
            Abi::Stdcall { stack_bytes: 36 },
            thunk_nt_create_file,
            &[
                handle_out_va,
                0x8000_0000, // GENERIC_READ
                obj_attr_va,
                iosb_va,
                0, // AllocationSize
                0, // FileAttributes
                1, // ShareAccess
                1, // CreateDisposition = FILE_OPEN
                0, // CreateOptions
            ],
        )?;

        // 3. Call the unimplemented D3D8 trap stub bound via SymbolManifest.
        dispatch.call_guest(
            ctx,
            mem,
            Abi::Stdcall { stack_bytes: 24 },
            TEST_D3D_CREATE_DEVICE_VA,
            &[0, 1, 0, 0, 0, 0],
        )?;

        Ok(())
    }

    #[test]
    fn boot_pipeline_runs_crt_kernel_calls_and_emits_structured_first_graphics_trap() {
        let ordinals = [291u16, 187u16];
        let xbe = build_boot_test_xbe(&ordinals);
        let vfs = Arc::new(VirtualFileSystem::new());

        let manifest = SymbolManifest {
            symbols: vec![SymbolDef {
                key: "d3d8::Direct3D_CreateDevice".to_owned(),
                va: TEST_D3D_CREATE_DEVICE_VA,
                size: 0x20,
                module: "d3d8".to_owned(),
                abi: Abi::Stdcall { stack_bytes: 24 },
                default_mode: DefaultMode::TrapStub,
            }],
        };

        let temp_dir = std::env::temp_dir().join(format!(
            "b3_boot_trap_test_{}",
            std::process::id()
        ));
        let trap_path = temp_dir.join("last_trap.json");
        let _ = fs::remove_file(&trap_path);

        let cfg = BootConfig {
            iso_path: None,
            headless: true,
            max_steps: None,
            stop_on_trap: true,
            trace_shims: false,
            trap_report_path: trap_path.clone(),
        };

        let err = run_xbe_image(&xbe, vfs, Some(&manifest), &cfg, |dispatch| {
            dispatch.register_recompiled(TEST_ENTRY_VA, lifted_entry_fn);
        })
        .expect_err("expected first graphics TrapStub to trap");

        match err {
            ExecTrap::UnimplementedShim(report) => {
                assert_eq!(report.symbol_key, "d3d8::Direct3D_CreateDevice");
                assert_eq!(report.module, "d3d8");
                assert_eq!(report.target_va, TEST_D3D_CREATE_DEVICE_VA);
            }
            other => panic!("expected ExecTrap::UnimplementedShim, got {other:?}"),
        }

        let json_text = fs::read_to_string(&trap_path).expect("last_trap.json should be written");
        let parsed: serde_json::Value =
            serde_json::from_str(&json_text).expect("last_trap.json should be valid JSON");
        assert_eq!(
            parsed["symbol_key"].as_str(),
            Some("d3d8::Direct3D_CreateDevice")
        );

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
