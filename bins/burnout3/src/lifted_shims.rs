//! Handwritten bringup shims and CLI entrypoint for the generated `b3-lifted-runner`.
//!
//! All verified runtime overrides live here (tracked in git) rather than inside
//! the gitignored `generated/lifted/b3-lifted-runner` crate, which is emitted as a
//! thin glue binary by `cargo xtask codegen`.

use std::fs::File;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use b3_runtime::{CpuContext, DispatchTable, ExecTrap, GuestMemory, SymbolManifest};
use b3_xbe::XbeImage;
use b3_xiso::{VirtualFileSystem, XisoReader};

use crate::boot::{BootConfig, DEFAULT_TRAP_REPORT_PATH, run_xbe_image};

static EXIT_AFTER_FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Function signature for a lifted guest entrypoint.
pub type LiftedFn = fn(&mut CpuContext, &GuestMemory, &DispatchTable) -> Result<(), ExecTrap>;

/// Entrypoints supplied by the thin auto-generated `b3-lifted-runner` crate.
#[derive(Clone, Copy)]
pub struct LiftedEntrypoints {
    /// Registers all lifted functions from `b3-lifted-index`.
    pub register_all: fn(&mut DispatchTable),
    /// Registers opt-level=3 lifted XMV/WMV2 functions from `b3-lifted-xmv`.
    pub register_xmv: fn(&mut DispatchTable),
    /// Optional lifted `XMVDecoder_GetNextFrame` (`0x002CCB1C`).
    pub xmv_get_next_frame: Option<LiftedFn>,
    /// Optional lifted `ConvertYUVToSurface` (`0x002CDC6D`) fallback.
    pub xmv_convert_yuv_fallback: Option<LiftedFn>,
}

/// CLI entrypoint invoked by the generated `b3-lifted-runner` binary.
pub fn run_lifted_cli(entrypoints: LiftedEntrypoints) -> ExitCode {
    let mut iso_path: Option<PathBuf> = None;
    let mut manifest_path: Option<PathBuf> = None;
    let mut headless = false;
    let mut stop_on_trap = false;
    let mut trace_shims = false;
    let mut exit_after_frame: Option<u64> = std::env::var("B3_EXIT_AFTER_FRAME")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--iso" => iso_path = args.next().map(PathBuf::from),
            "--manifest" => manifest_path = args.next().map(PathBuf::from),
            "--headless" => headless = true,
            "--stop-on-trap" => stop_on_trap = true,
            "--trace-shims" => trace_shims = true,
            "--exit-after-frame" => {
                exit_after_frame = args.next().and_then(|v| v.parse::<u64>().ok());
            }
            _ => {}
        }
    }
    if let Some(n) = exit_after_frame {
        EXIT_AFTER_FRAME.store(n, std::sync::atomic::Ordering::Relaxed);
    }
    let iso_path = iso_path.expect("missing --iso <path>");
    let iso_file = File::open(&iso_path).expect("failed to open ISO");
    let mut reader = XisoReader::open(iso_file).expect("failed to parse XISO");
    let xbe_bytes = reader
        .read_all(r"D:\default.xbe")
        .expect("failed to read default.xbe");
    let xbe = XbeImage::parse(xbe_bytes).expect("failed to parse default.xbe");
    for imp in xbe.kernel_imports() {
        if matches!(
            imp.thunk_slot_va,
            0x0036B7C0
                | 0x0036B7C4
                | 0x0036B7C8
                | 0x0036B8D4
                | 0x0036B8D0
                | 0x0036B7FC
                | 0x0036B838
                | 0x0036B7D8
        ) {
            eprintln!(
                "imp slot {:#010X} => ord {} ({})",
                imp.thunk_slot_va, imp.ordinal, imp.name
            );
        }
    }
    eprintln!("tls={:?}", xbe.tls());

    let mut vfs = VirtualFileSystem::new();
    vfs.mount_d_iso(&iso_path).expect("failed to mount ISO");
    let t_dir = PathBuf::from("target/xbox-fs/T");
    let u_dir = PathBuf::from("target/xbox-fs/U");
    let z_dir = PathBuf::from("target/xbox-fs/Z");
    let _ = std::fs::create_dir_all(&t_dir);
    let _ = std::fs::create_dir_all(&u_dir);
    let _ = std::fs::create_dir_all(&z_dir);
    let _ = vfs.mount_t_dir(&t_dir);
    let _ = vfs.mount_u_dir(&u_dir);
    let _ = vfs.mount_z_dir(&z_dir);
    let vfs = Arc::new(vfs);

    let manifest = manifest_path
        .as_ref()
        .map(|p| SymbolManifest::load_toml(p).expect("failed to load manifest"));

    let cfg = BootConfig {
        iso_path: Some(iso_path),
        headless,
        max_steps: None,
        stop_on_trap,
        trace_shims,
        trap_report_path: PathBuf::from(DEFAULT_TRAP_REPORT_PATH),
    };

    match run_xbe_image(&xbe, vfs, manifest.as_ref(), &cfg, |dispatch| {
        register_bringup_shims(dispatch, &entrypoints);
    }) {
        Ok(()) => {
            println!("b3-lifted-runner: clean exit!");
            ExitCode::SUCCESS
        }
        Err(ExecTrap::UnimplementedShim(report)) => {
            eprintln!("{}", report.format_human());
            ExitCode::SUCCESS
        }
        Err(trap) => {
            eprintln!("b3-lifted-runner: execution trapped: {trap}");
            ExitCode::SUCCESS
        }
    }
}

/// Registers all lifted shards plus verified retail XDK 1.0.5849 bringup shims.
pub fn register_bringup_shims(dispatch: &mut DispatchTable, entrypoints: &LiftedEntrypoints) {
    (entrypoints.register_all)(dispatch);
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0014, "D3DDevice_Clear"),
        "D3DDevice_Clear shim not registered"
    );
    dispatch.register_native_va(
        0x0034C2E0,
        "d3d8::D3DDevice_Clear_trace",
        Arc::new(|ctx, mem, table| {
            static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let c = CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if c < 5 || c % 200 == 0 {
                let s53c = mem.read_u32(0x004115E8u32.wrapping_add(0x53C)).unwrap_or(0);
                let st24 = if s53c != 0 {
                    mem.read_u32(s53c.wrapping_add(0x24)).unwrap_or(0)
                } else {
                    0
                };
                let st24_h = if s53c != 0 && st24 <= 16 {
                    let b = mem.read_u8(0x001CE908u32.wrapping_add(st24)).unwrap_or(0) as u32;
                    mem.read_u32(0x001CE8E8u32.wrapping_add(b * 4)).unwrap_or(0)
                } else {
                    0
                };
                let s238 = mem.read_u32(0x004D4008u32.wrapping_add(0x238)).unwrap_or(0);
                let s5f0 = mem.read_u32(0x004115E8u32.wrapping_add(0x5F0)).unwrap_or(0);
                let s544 = mem.read_u32(0x004115E8u32.wrapping_add(0x544)).unwrap_or(0);
                eprintln!(
                    "TRACE Clear(#{c}) s238={s238} s5f0={s5f0} s544={s544} s53c={s53c:#010X} st24={st24} h={st24_h:#010X}"
                );
            }
            table.call(ctx, mem, 0x7F10_0014)
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0008, "D3DDevice_Swap"),
        "D3DDevice_Swap shim not registered"
    );
    let swap_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let swap_count_cb = Arc::clone(&swap_count);
    dispatch.register_native_va(
        0x00351090,
        "d3d8::D3DDevice_Swap_trace",
        Arc::new(move |ctx, mem, table| {
            let flags = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let caller = b3_runtime::read_ret_addr(ctx, mem)?;
            let frame = swap_count_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            b3_xbox_xpp::set_virtual_frame(frame);
            if frame <= 10 || frame % 60 == 0 {
                eprintln!(
                    "TRACE D3DDevice_Swap(frame={frame}, flags={flags:#x}) caller={caller:#010X}"
                );
            }
            let res = table.call(ctx, mem, 0x7F10_0008);
            let limit = EXIT_AFTER_FRAME.load(std::sync::atomic::Ordering::Relaxed);
            if limit > 0 && frame >= limit {
                eprintln!("EXIT_AFTER_FRAME f={frame}");
                std::process::exit(0);
            }
            res
        }),
    );
    dispatch.register_native_va(
        0x003518E0,
        "d3d8::D3DDevice_MakeSpace_inner",
        Arc::new(|ctx, mem, _| {
            let p_dev = mem.read_u32(0x0035FB48).unwrap_or(0);
            let (push_base, push_limit) = if p_dev != 0 {
                let b = mem.read_u32(p_dev.wrapping_add(0x24)).unwrap_or(0x7000_3000);
                let lim = mem
                    .read_u32(p_dev.wrapping_add(0x04))
                    .unwrap_or(b.wrapping_add(0x0020_0000));
                let _ = mem.write_u32(p_dev, b);
                (b, lim)
            } else {
                (0x7000_3000, 0x7020_0000)
            };
            // Keep retail XDK 5849 inline pushbuffer cursor/limit globals in sync so
            // SetVertexShaderConstant* (0x0034F840/0x0034F8A0) don't spin forever here.
            let _ = mem.write_u32(0x0035D6A0, push_base);
            let _ = mem.write_u32(0x0035D6A4, push_limit.max(push_base.wrapping_add(0x1000)));
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 8 }, push_base)?;
            Ok(())
        }),
    );
    // D3DDevice_SetScissors(Count, Exclusive, pRects) stdcall(12) at 0x0034E1B0.
    // Updates guest D3DDevice scissor cache without writing raw NV097 pushbuffer commands.
    dispatch.register_native_va(
        0x0034E1B0,
        "d3d8::D3DDevice_SetScissors",
        Arc::new(|ctx, mem, _| {
            let count = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let exclusive = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            let p_rects = b3_runtime::read_stack_arg(ctx, mem, 2)?;
            let p_dev = mem.read_u32(0x0035FB48).unwrap_or(0);
            if p_dev != 0 {
                let _ = mem.write_u32(p_dev.wrapping_add(0x1C00), count);
                let _ = mem.write_u32(p_dev.wrapping_add(0x1C04), exclusive);
                if p_rects != 0 && count > 0 {
                    let n = (count as usize).min(8);
                    let mut buf = vec![0u8; n * 16];
                    if mem.read_bytes(p_rects, &mut buf).is_ok() {
                        let _ = mem.write_bytes(p_dev.wrapping_add(0x1B80), &buf);
                    }
                }
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 12 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x0034DCA0,
        "d3d8::D3DDevice_SetTexture_real",
        Arc::new(|ctx, mem, table| {
            let stage = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let p_tex = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if p_tex != 0 && CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 30 {
                let common = mem.read_u32(p_tex).unwrap_or(0);
                let data_ptr = mem.read_u32(p_tex.wrapping_add(4)).unwrap_or(0);
                let fmt_dw = mem.read_u32(p_tex.wrapping_add(12)).unwrap_or(0);
                eprintln!(
                    "TRACE REAL SetTexture(st={stage}, p={p_tex:#010X}, common={common:#010X}, data={data_ptr:#010X}, fmt={fmt_dw:#010X})"
                );
            }
            let p_dev = mem.read_u32(0x0035FB48).unwrap_or(0);
            if p_dev != 0 && stage < 4 {
                let _ = mem.write_u32(p_dev.wrapping_add(0x0F88 + stage * 4), p_tex);
            }
            table.call(ctx, mem, 0x7F10_0028)
        }),
    );
    dispatch.register_native_va(
        0x00351490,
        "d3d8::D3DDevice_MakeSpace_trace",
        Arc::new(|ctx, mem, _| {
            let caller = b3_runtime::read_ret_addr(ctx, mem)?;
            let sz = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            eprintln!("TRACE D3DDevice_MakeSpace(sz={sz:#x}) caller={caller:#010X}");
            let p_dev = mem.read_u32(0x0035FB48).unwrap_or(0);
            let push_base = if p_dev != 0 {
                mem.read_u32(p_dev).unwrap_or(0x7000_3000)
            } else {
                0x7000_3000
            };
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, push_base)?;
            Ok(())
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0018, "D3DDevice_DrawVerticesUP"),
        "D3DDevice_DrawVerticesUP shim not registered"
    );
    let draw_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let draw_count_cb = Arc::clone(&draw_count);
    let last_tex_va = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let last_tex_cb1 = Arc::clone(&last_tex_va);
    let last_tex_cb2 = Arc::clone(&last_tex_va);
    dispatch.register_native_va(
        0x0034FD80,
        "d3d8::D3DDevice_DrawVerticesUP_trace",
        Arc::new(move |ctx, mem, table| {
            let _prim = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let vcount = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            let p_data = b3_runtime::read_stack_arg(ctx, mem, 2)?;
            let stride = b3_runtime::read_stack_arg(ctx, mem, 3)?;
            let n = draw_count_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if std::env::var_os("B3_TRACE_UP").is_some()
                && (n == 600 || (n > 400 && vcount > 4 && n % 20 == 0))
            {
                let lt = last_tex_cb1.load(std::sync::atomic::Ordering::Relaxed);
                let p_ras = mem.read_u32(0x004A1B78).unwrap_or(0);
                let fmt_ras = if p_ras != 0 {
                    mem.read_u32(p_ras.wrapping_add(12)).unwrap_or(0)
                } else {
                    0
                };
                let fmt_lt = if lt != 0 {
                    mem.read_u32(lt.wrapping_add(12)).unwrap_or(0)
                } else {
                    0
                };
                eprintln!(
                    "TRACE UP #{n} vc={vcount} st={stride} data={p_data:#010X} ras={p_ras:#010X}(fmt={fmt_ras:#010X}) lt={lt:#010X}(fmt={fmt_lt:#010X})"
                );
            }
            if n > 2000 && n < 2400 && stride == 24 && vcount <= 12 {
                let p_ras = mem.read_u32(0x004A1B78).unwrap_or(0);
                let fmt_ras = if p_ras != 0 {
                    mem.read_u32(p_ras.wrapping_add(12)).unwrap_or(0)
                } else {
                    0
                };
                let x0 = f32::from_bits(mem.read_u32(p_data).unwrap_or(0));
                let y0 = f32::from_bits(mem.read_u32(p_data + 4).unwrap_or(0));
                let x1 = f32::from_bits(mem.read_u32(p_data + 24 * (vcount - 1)).unwrap_or(0));
                let y1 = f32::from_bits(mem.read_u32(p_data + 24 * (vcount - 1) + 4).unwrap_or(0));
                if (x1 - x0).abs() > 200.0 && (y1 - y0).abs() > 60.0 {
                    eprintln!(
                        "TRACE BIG_QUAD #{n} vc={vcount} ({x0:.0},{y0:.0})->({x1:.0},{y1:.0}) ras={p_ras:#010X}(fmt={fmt_ras:#010X})"
                    );
                }
            }
            table.call(ctx, mem, 0x7F10_0018)
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0028, "D3DDevice_SetTexture"),
        "D3DDevice_SetTexture shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_002C, "D3DDevice_SetPalette"),
        "D3DDevice_SetPalette shim not registered"
    );
    dispatch.register_native_va(
        0x0034DE60,
        "d3d8::D3DDevice_SetPalette_real",
        Arc::new(move |ctx, mem, table| {
            let stage = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let p_pal = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            let p_dev = mem.read_u32(0x0035FB48).unwrap_or(0);
            if p_dev != 0 && stage < 4 {
                let _ = mem.write_u32(p_dev.wrapping_add(0x0F98 + stage * 4), p_pal);
            }
            let _ = (&last_tex_cb2, p_pal);
            table.call(ctx, mem, 0x7F10_002C)
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0020, "D3DDevice_SetVertexShader"),
        "D3DDevice_SetVertexShader shim not registered"
    );
    // D3DDevice_SetVertexShaderConstantNotInlineFast (0x0034F9A0):
    // ecx = Register, edx = pConstantData, [esp+4] = ConstantCount in DWORDs (stdcall(4)).
    dispatch.register_native_va(
        0x0034F9A0,
        "d3d8::D3DDevice_SetVertexShaderConstantNotInlineFast",
        Arc::new(|ctx, mem, _| {
            let reg = ctx.ecx;
            let p_data = ctx.edx;
            let dwords = b3_runtime::read_stack_arg(ctx, mem, 0).unwrap_or(0);
            static SEEN: std::sync::OnceLock<
                std::sync::Mutex<std::collections::HashSet<(u32, u32)>>,
            > = std::sync::OnceLock::new();
            let set = SEEN.get_or_init(Default::default);
            if let Ok(mut s) = set.lock()
                && s.insert((reg, dwords))
            {
                let f0 = f32::from_bits(mem.read_u32(p_data).unwrap_or(0));
                let f1 = f32::from_bits(mem.read_u32(p_data + 4).unwrap_or(0));
                let f2 = f32::from_bits(mem.read_u32(p_data + 8).unwrap_or(0));
                let f3 = f32::from_bits(mem.read_u32(p_data + 12).unwrap_or(0));
                eprintln!(
                    "TRACE SetVSC_NIF reg={reg}({reg:#x}) dwords={dwords} p={p_data:#010X} [{f0:.3}, {f1:.3}, {f2:.3}, {f3:.3}]"
                );
            }
            if reg < 192 && p_data != 0 && dwords > 0 {
                let max_bytes = ((192 - reg) as usize) * 16;
                let nbytes = (dwords as usize).saturating_mul(4).min(max_bytes);
                let mut buf = vec![0u8; nbytes];
                if mem.read_bytes(p_data, &mut buf).is_ok() {
                    let _ = mem.write_bytes(0x0035FDF8u32.wrapping_add(reg << 4), &buf);
                }
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0024, "D3DDevice_SetViewport"),
        "D3DDevice_SetViewport shim not registered"
    );
    dispatch.register_native_va(
        0x0034D530,
        "d3d8::SetViewport_trace",
        Arc::new(|ctx, mem, table| {
            let vp = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            if vp != 0 {
                let x = mem.read_u32(vp).unwrap_or(0);
                let y = mem.read_u32(vp + 4).unwrap_or(0);
                let w = mem.read_u32(vp + 8).unwrap_or(0);
                let h = mem.read_u32(vp + 12).unwrap_or(0);
                let minz = mem.read_u32(vp + 16).unwrap_or(0);
                let maxz = mem.read_u32(vp + 20).unwrap_or(0x3F80_0000);
                // Keep retail XDK 5849 pDev->m_Viewport (+0x0EE0) in sync so 0x00040660 works.
                let p_dev = mem.read_u32(0x0035FB48).unwrap_or(0);
                if p_dev != 0 {
                    let base = p_dev.wrapping_add(0x0EE0);
                    let _ = mem.write_u32(base, x);
                    let _ = mem.write_u32(base + 4, y);
                    let _ = mem.write_u32(base + 8, w);
                    let _ = mem.write_u32(base + 12, h);
                    let _ = mem.write_u32(base + 16, minz);
                    let _ = mem.write_u32(base + 20, maxz);
                }
                static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
                    eprintln!("TRACE D3DDevice_SetViewport(x={x}, y={y}, w={w}, h={h})");
                }
            }
            table.call(ctx, mem, 0x7F10_0024)
        }),
    );
    // D3DDevice_SetTransform (0x0034D410, stdcall(8)): updates pDev->m_Transform[state] (+0x0C60)
    // AND mirrors into HLE state so View/Proj/World stay 100% synced.
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0034, "D3DDevice_SetTransform"),
        "D3DDevice_SetTransform shim not registered"
    );
    dispatch.register_native_va(
        0x0034D410,
        "d3d8::D3DDevice_SetTransform_real",
        Arc::new(|ctx, mem, table| {
            let state = b3_runtime::read_stack_arg(ctx, mem, 0).unwrap_or(0);
            let p_mat = b3_runtime::read_stack_arg(ctx, mem, 1).unwrap_or(0);
            let p_dev = mem.read_u32(0x0035FB48).unwrap_or(0);
            if p_dev != 0 && p_mat != 0 && state < 4 {
                let mut buf = [0u8; 64];
                if mem.read_bytes(p_mat, &mut buf).is_ok() {
                    let dst = p_dev.wrapping_add(0x0C60 + (state << 6));
                    let _ = mem.write_bytes(dst, &buf);
                }
                let flags = mem.read_u32(0x0035FB50).unwrap_or(0);
                let bit = mem
                    .read_u32(0x0035BEB4u32.wrapping_add(state << 2))
                    .unwrap_or(0);
                let _ = mem.write_u32(0x0035FB50, flags | bit);
            }
            static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            static NON_CUBE_CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let caller = b3_runtime::read_ret_addr(ctx, mem).unwrap_or(0);
            let is_cube = matches!(caller, 0x0003FFA8 | 0x00040251 | 0x0004063C);
            if n < 10 || (!is_cube && NON_CUBE_CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20) {
                let r = |off: u32| f32::from_bits(mem.read_u32(p_mat.wrapping_add(off)).unwrap_or(0));
                eprintln!(
                    "TRACE SetTransform(#{n} st={state}) caller={caller:#010X} r0=[{:.3},{:.3},{:.3},{:.3}] r3=[{:.3},{:.3},{:.3},{:.3}]",
                    r(0), r(4), r(8), r(12), r(48), r(52), r(56), r(60)
                );
            }
            table.call(ctx, mem, 0x7F10_0034)
        }),
    );
    // RwCameraBeginUpdate (0x001D9290): tail-calls [cam + 0x18]. Trace to see what callback runs.
    dispatch.register_native_va(
        0x001D9290,
        "rw::RwCameraBeginUpdate_trace",
        Arc::new(|ctx, mem, table| {
            let cam = b3_runtime::read_stack_arg(ctx, mem, 0).unwrap_or(0);
            let cb = if cam != 0 {
                mem.read_u32(cam.wrapping_add(0x18)).unwrap_or(0)
            } else {
                0
            };
            static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n < 5 || (cam != 0x0101D330 && n < 40) {
                let caller = b3_runtime::read_ret_addr(ctx, mem).unwrap_or(0);
                let inner_base = mem.read_u32(0x0041B2FC).unwrap_or(0);
                let inner_cb = if cb == 0x001EF850 && inner_base != 0 {
                    mem.read_u32(inner_base.wrapping_add(cam).wrapping_add(0x10)).unwrap_or(0)
                } else {
                    0
                };
                eprintln!(
                    "TRACE RwCameraBeginUpdate(#{n}) caller={caller:#010X} cam={cam:#010X} cb={cb:#010X} inner_cb={inner_cb:#010X}"
                );
            }
            if cb == 0 {
                b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Cdecl, 0)?;
                return Ok(());
            }
            ctx.eax = cam;
            ctx.eip = cb;
            table.call(ctx, mem, cb)
        }),
    );
    dispatch.register_native_va(
        0x0034CAF0,
        "d3d8::D3DDevice_GetDisplayMode",
        Arc::new(|ctx, mem, _| {
            let p_mode = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            if p_mode != 0 {
                mem.write_u32(p_mode, 640)?;
                mem.write_u32(p_mode.wrapping_add(4), 480)?;
                mem.write_u32(p_mode.wrapping_add(8), 60)?;
                mem.write_u32(p_mode.wrapping_add(12), 0)?;
                mem.write_u32(p_mode.wrapping_add(16), 0x12)?; // D3DFMT_LIN_X8R8G8B8
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x003558A0,
        "d3d8::FlushPixelShaderState",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x00355F50,
        "d3d8::LazySetState",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    // D3DDevice_LazySetState_core (0x00358FB0, stdcall(0)): clears NV2A dirty flags
    // (`0x0035FB50 &= 0xC000_0070`) without writing raw NV097 state packets to m_pPush.
    dispatch.register_native_va(
        0x00358FB0,
        "d3d8::LazySetState_core",
        Arc::new(|ctx, mem, _| {
            let caller = b3_runtime::read_ret_addr(ctx, mem).unwrap_or(0);
            let flags = mem.read_u32(0x0035FB50).unwrap_or(0);
            let _ = mem.write_u32(0x0035FB50, flags & 0xC000_0070);
            let p_dev = mem.read_u32(0x0035FB48).unwrap_or(0);
            static LOGGED_CALLER: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if p_dev != 0 {
                let m_push = mem.read_u32(p_dev).unwrap_or(0);
                let m_lim = mem.read_u32(p_dev.wrapping_add(0x04)).unwrap_or(0);
                let m_base = mem.read_u32(p_dev.wrapping_add(0x24)).unwrap_or(0);
                if m_push == 0 || m_lim == 0 || !LOGGED_CALLER.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    static LOGGED_ZERO: std::sync::atomic::AtomicU32 =
                        std::sync::atomic::AtomicU32::new(0);
                    if LOGGED_ZERO.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
                        eprintln!(
                            "TRACE LazySetState_core caller={caller:#010X} p_dev={p_dev:#010X} m_push={m_push:#010X} m_base={m_base:#010X} m_lim={m_lim:#010X} flags={flags:#010X}"
                        );
                    }
                }
                if m_push == 0 {
                    let safe_base = if m_base != 0 { m_base } else { 0x7000_3000 };
                    let safe_lim = if m_lim > safe_base {
                        m_lim
                    } else {
                        safe_base.wrapping_add(0x0020_0000)
                    };
                    let _ = mem.write_u32(p_dev, safe_base);
                    let _ = mem.write_u32(p_dev.wrapping_add(0x04), safe_lim);
                }
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    // D3DDevice_LazySetVertexStreams (0x00359040, stdcall(8)): clears vertex dirty flags
    // (`0x0035FB50 &= 0xFFFF_FFAF`) without writing raw NV097 0x401760/0x41720 packets.
    dispatch.register_native_va(
        0x00359040,
        "d3d8::LazySetVertexStreams",
        Arc::new(|ctx, mem, _| {
            let flags = mem.read_u32(0x0035FB50).unwrap_or(0);
            let _ = mem.write_u32(0x0035FB50, flags & 0xFFFF_FFAF);
            let p_dev = b3_runtime::read_stack_arg(ctx, mem, 0).unwrap_or(0);
            let base_vtx = b3_runtime::read_stack_arg(ctx, mem, 1).unwrap_or(0);
            if p_dev != 0 {
                let _ = mem.write_u32(p_dev.wrapping_add(0x20), base_vtx);
                static LOGGED: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                let m_push = mem.read_u32(p_dev).unwrap_or(0);
                if m_push == 0 && !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    let g_dev = mem.read_u32(0x0035FB48).unwrap_or(0);
                    eprintln!(
                        "TRACE WARN: LazySetVertexStreams saw m_pPush=0 (p_dev={p_dev:#010X}, g_pDev={g_dev:#010X})"
                    );
                }
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x0034E0E0,
        "d3d8::D3DDevice_SetTile",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x003568C5,
        "d3d8::CMiniport_DestroyTile",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x00351770,
        "d3d8::D3DDevice_BlockOnTime",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x00351A30,
        "d3d8::D3DDevice_KickOff",
        Arc::new(|ctx, mem, _| {
            let caller = b3_runtime::read_ret_addr(ctx, mem)?;
            eprintln!("TRACE D3DDevice_KickOff() caller={caller:#010X}");
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x00351BD0,
        "d3d8::D3DDevice_BlockUntilIdle",
        Arc::new(|ctx, mem, _| {
            let caller = b3_runtime::read_ret_addr(ctx, mem)?;
            eprintln!("TRACE D3DDevice_BlockUntilIdle() caller={caller:#010X}");
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x0034F6D0, "D3DDevice_SetVertexShader"),
        "D3DDevice_SetVertexShader shim not registered"
    );
    // D3DDevice_SetVertexShaderConstant1 (0x0034F840): ecx=reg, edx=pData (16 bytes, stdcall(0)).
    dispatch.register_native_va(
        0x0034F840,
        "d3d8::D3DDevice_SetVertexShaderConstant1",
        Arc::new(|ctx, mem, _| {
            let reg = ctx.ecx;
            let p_data = ctx.edx;
            static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> =
                std::sync::OnceLock::new();
            let set = SEEN.get_or_init(Default::default);
            if let Ok(mut s) = set.lock()
                && s.insert(reg)
            {
                let f0 = f32::from_bits(mem.read_u32(p_data).unwrap_or(0));
                let f1 = f32::from_bits(mem.read_u32(p_data + 4).unwrap_or(0));
                let f2 = f32::from_bits(mem.read_u32(p_data + 8).unwrap_or(0));
                let f3 = f32::from_bits(mem.read_u32(p_data + 12).unwrap_or(0));
                eprintln!(
                    "TRACE SetVSC_1 reg={reg}({reg:#x}) p={p_data:#010X} [{f0:.3}, {f1:.3}, {f2:.3}, {f3:.3}]"
                );
            }
            if reg < 192 && p_data != 0 {
                let mut buf = [0u8; 16];
                if mem.read_bytes(p_data, &mut buf).is_ok() {
                    let _ = mem.write_bytes(0x0035FDF8u32.wrapping_add(reg << 4), &buf);
                }
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    // D3DDevice_SetVertexShaderConstant4 (0x0034F8F0): ecx=reg, edx=pData (64 bytes, stdcall(0)).
    dispatch.register_native_va(
        0x0034F8F0,
        "d3d8::D3DDevice_SetVertexShaderConstant4",
        Arc::new(|ctx, mem, _| {
            let reg = ctx.ecx;
            let p_data = ctx.edx;
            static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> =
                std::sync::OnceLock::new();
            let set = SEEN.get_or_init(Default::default);
            if let Ok(mut s) = set.lock()
                && s.insert(reg)
            {
                let f0 = f32::from_bits(mem.read_u32(p_data).unwrap_or(0));
                let f1 = f32::from_bits(mem.read_u32(p_data + 4).unwrap_or(0));
                let f2 = f32::from_bits(mem.read_u32(p_data + 8).unwrap_or(0));
                let f3 = f32::from_bits(mem.read_u32(p_data + 12).unwrap_or(0));
                eprintln!(
                    "TRACE SetVSC_4 reg={reg}({reg:#x}) p={p_data:#010X} [{f0:.3}, {f1:.3}, {f2:.3}, {f3:.3}]"
                );
                if reg == 96 {
                    for row in 1..4u32 {
                        let base = p_data + row * 16;
                        let r0 = f32::from_bits(mem.read_u32(base).unwrap_or(0));
                        let r1 = f32::from_bits(mem.read_u32(base + 4).unwrap_or(0));
                        let r2 = f32::from_bits(mem.read_u32(base + 8).unwrap_or(0));
                        let r3 = f32::from_bits(mem.read_u32(base + 12).unwrap_or(0));
                        eprintln!("  row{row}: [{r0:.4}, {r1:.4}, {r2:.4}, {r3:.4}]");
                    }
                }
            }
            if reg < 192 && p_data != 0 {
                let max_bytes = ((192 - reg) as usize) * 16;
                let nbytes = 64usize.min(max_bytes);
                let mut buf = vec![0u8; nbytes];
                if mem.read_bytes(p_data, &mut buf).is_ok() {
                    let _ = mem.write_bytes(0x0035FDF8u32.wrapping_add(reg << 4), &buf);
                }
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    // D3DDevice_SetVertexShaderConstant1Fast (0x0034F8A0): fastcall ecx=reg, edx=pData.
    // Retail XDK 5849 writes only to the pushbuffer; mirror into 0x0035FDF8 so HLE 3D draws
    // see the live WVP/world/light constants.
    dispatch.register_native_va(
        0x0034F8A0,
        "d3d8::D3DDevice_SetVertexShaderConstant1Fast",
        Arc::new(|ctx, mem, _| {
            let reg = ctx.ecx;
            let p_data = ctx.edx;
            static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> =
                std::sync::OnceLock::new();
            let set = SEEN.get_or_init(Default::default);
            if let Ok(mut s) = set.lock()
                && s.insert(reg)
            {
                let f0 = f32::from_bits(mem.read_u32(p_data).unwrap_or(0));
                let f1 = f32::from_bits(mem.read_u32(p_data + 4).unwrap_or(0));
                let f2 = f32::from_bits(mem.read_u32(p_data + 8).unwrap_or(0));
                let f3 = f32::from_bits(mem.read_u32(p_data + 12).unwrap_or(0));
                eprintln!(
                    "TRACE SetVSC_1F reg={reg}({reg:#x}) p={p_data:#010X} [{f0:.3}, {f1:.3}, {f2:.3}, {f3:.3}]"
                );
            }
            if reg < 192 && p_data != 0 {
                let mut buf = [0u8; 16];
                if mem.read_bytes(p_data, &mut buf).is_ok() {
                    let _ = mem.write_bytes(0x0035FDF8u32.wrapping_add(reg << 4), &buf);
                }
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x0034E790, "D3DDevice_SetPixelShader"),
        "D3DDevice_SetPixelShader shim not registered"
    );
    // D3DDevice_SetPixelShaderConstant (0x0034E9A0): retail XDK 5849 internal helper
    // taking ecx=StartRegister, eax=ConstantCount, [esp+4]=pConstantData (stdcall(4)).
    // Avoids dereferencing pDev->m_pPixelShader (+0x784) which is null under HLE SetPixelShader.
    dispatch.register_native_va(
        0x0034E9A0,
        "d3d8::D3DDevice_SetPixelShaderConstant_xdk",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x0034CBF0, "D3DDevice_SetRenderTarget"),
        "D3DDevice_SetRenderTarget shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0030, "D3DDevice_SetStreamSource"),
        "D3DDevice_SetStreamSource shim not registered"
    );
    // D3DDevice_SetStreamSource (0x0034EDB0, stdcall(12)): updates both retail XDK 5849
    // D3D__Streams[] (0x0035D2C0, 12 bytes/entry: stride, offset, pVB) and HLE state.
    dispatch.register_native_va(
        0x0034EDB0,
        "d3d8::D3DDevice_SetStreamSource_real",
        Arc::new(|ctx, mem, table| {
            let stream = b3_runtime::read_stack_arg(ctx, mem, 0).unwrap_or(0);
            let p_vb = b3_runtime::read_stack_arg(ctx, mem, 1).unwrap_or(0);
            let stride = b3_runtime::read_stack_arg(ctx, mem, 2).unwrap_or(0);
            if stream < 16 {
                let off = 0x0035D2C0u32.wrapping_add(stream.wrapping_mul(12));
                let _ = mem.write_u32(off, stride);
                let _ = mem.write_u32(off.wrapping_add(8), p_vb);
            }
            let flags = mem.read_u32(0x0035FB50).unwrap_or(0);
            let _ = mem.write_u32(0x0035FB50, flags | 0x70);
            table.call(ctx, mem, 0x7F10_0030)
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x00350000, "D3DDevice_DrawIndexedVertices"),
        "D3DDevice_DrawIndexedVertices shim not registered"
    );
    // D3DDevice_SetTextureState_BorderColor (0x00355570, stdcall(8)) and
    // D3DDevice_SetTextureState_ColorKeyColor (0x003555C0, stdcall(8)) write directly to m_pPush.
    dispatch.register_native_va(
        0x00355570,
        "d3d8::D3DDevice_SetTextureState_BorderColor",
        Arc::new(|ctx, mem, _| {
            let stage = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let val = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            if stage < 4 {
                let _ = mem.write_u32(0x0035D50Cu32.wrapping_add(stage << 7), val);
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x003555C0,
        "d3d8::D3DDevice_SetTextureState_ColorKeyColor",
        Arc::new(|ctx, mem, _| {
            let stage = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let val = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            if stage < 4 {
                let _ = mem.write_u32(0x0035D510u32.wrapping_add(stage << 7), val);
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x003553F0,
        "d3d8::D3DDevice_SetTextureState_TexCoordIndex",
        Arc::new(|ctx, mem, _| {
            let stage = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let val = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            if stage < 4 {
                let _ = mem.write_u32(0x0035D508u32.wrapping_add(stage << 7), val);
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x00355610, "D3DDevice_SetTextureStageState_NotInline"),
        "D3DDevice_SetTextureStageState_NotInline shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0004, "D3DDevice_SetRenderState_Simple"),
        "D3DDevice_SetRenderState_Simple shim not registered"
    );
    dispatch.register_native_va(
        0x00355390,
        "d3d8::SetRenderState_trace",
        Arc::new(|ctx, mem, table| {
            let st = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let val = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            let caller = b3_runtime::read_ret_addr(ctx, mem)?;
            if st == 0x39 {
                eprintln!("TRACE SetRenderState(state={st:#x}, val={val:#x}) caller={caller:#010X}");
            }
            table.call(ctx, mem, 0x7F10_0004)
        }),
    );
    // Retail Xbox D3D8 HLE bindings (XDK 1.0.5849 statically linked into default.xbe).
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0000, "Direct3D_CreateDevice"),
        "Direct3D_CreateDevice shim not registered"
    );
    dispatch.register_native_va(
        0x7F10_000C,
        "rw::stdFunc::RasterCreate_ok",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Cdecl, 1)?;
            Ok(())
        }),
    );
    let show_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let show_count_cb = Arc::clone(&show_count);
    dispatch.register_native_va(
        0x7F10_001C,
        "rw::stdFunc::RasterShowRaster",
        Arc::new(move |ctx, mem, table| {
            let n = show_count_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            b3_xbox_xpp::set_virtual_frame(n);
            if n <= 10 || n % 60 == 0 {
                eprintln!("TRACE rw::RasterShowRaster(frame={n})");
            }
            let _ = table.call_guest(
                ctx,
                mem,
                b3_runtime::Abi::Stdcall { stack_bytes: 4 },
                0x7F10_0008,
                &[0],
            );
            let limit = EXIT_AFTER_FRAME.load(std::sync::atomic::Ordering::Relaxed);
            if limit > 0 && n >= limit {
                eprintln!("EXIT_AFTER_FRAME f={n}");
                std::process::exit(0);
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Cdecl, 1)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x00351D00,
        "d3d8::Direct3D_CreateDevice_retail",
        Arc::new(|ctx, mem, table| {
            let pp_device = b3_runtime::read_stack_arg(ctx, mem, 5)?;
            let res = table.call(ctx, mem, 0x7F10_0000);
            if res.is_ok() && pp_device != 0 {
                let p_dev = mem.read_u32(pp_device).unwrap_or(0);
                eprintln!(
                    "TRACE Direct3D_CreateDevice -> p_dev={p_dev:#010X} pp_device={pp_device:#010X}"
                );
                if p_dev != 0 {
                    let _ = mem.write_u32(0x0035FB48, p_dev);
                }
                if mem.read_u32(0x007592F8).unwrap_or(0) == 0 {
                    let _ = mem.write_u32(0x007592F8, 0x7F10_000C);
                }
                if mem.read_u32(0x007592EC).unwrap_or(0) == 0 {
                    let _ = mem.write_u32(0x007592EC, 0x7F10_000C);
                }
                if mem.read_u32(0x00759310).unwrap_or(0) == 0 {
                    let _ = mem.write_u32(0x00759310, 0x7F10_000C);
                }
                if mem.read_u32(0x00759338).unwrap_or(0) == 0 {
                    let _ = mem.write_u32(0x00759338, 0x7F10_001C);
                }
            }
            res
        }),
    );
    dispatch.register_native_va(
        0x0034C8A0,
        "d3d8::D3DResource_Release_trace",
        Arc::new(|ctx, mem, _| {
            let p_res = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let caller = b3_runtime::read_ret_addr(ctx, mem)?;
            static REL_CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if REL_CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
                eprintln!("TRACE D3DResource_Release(p_res={p_res:#010X}) caller={caller:#010X}");
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 1)?;
            Ok(())
        }),
    );
    // Batch-bind verified stdcall signatures for retail Xbox DSound wrappers (shard 1d).
    let seen_dsound = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<u32>::new()));
    for &(va, stack_bytes) in &[
        (0x002F4201u32, 4u16),
        (0x002F4217, 4),
        (0x002F5500, 8),
        (0x002F551C, 20),
        (0x002F5543, 20),
        (0x002F556A, 24),
        (0x002F5594, 4),
        (0x002F55AC, 8),
        (0x002F55C8, 12),
        (0x002F55E8, 12),
        (0x002F5608, 4),
        (0x002F5620, 8),
        (0x002F563C, 8),
        (0x002F5658, 8),
        (0x002F5674, 16),
        (0x002F5698, 4),
        (0x002F56B0, 16),
        (0x002F56D4, 12),
        (0x002F56F4, 8),
        (0x002F5710, 12),
        (0x002F5730, 8),
        (0x002F574C, 8),
        (0x002F5751, 8),
        (0x002F5756, 8),
        (0x002F575B, 8),
        (0x002F5760, 16),
        (0x002F6038, 8),
        (0x002F6054, 8),
        (0x002F6070, 8),
        (0x002F608C, 12),
        (0x002F60AC, 16),
        (0x002F60D0, 12),
        (0x002F60F0, 12),
        (0x002F6110, 8),
        (0x002F6115, 4),
        (0x002F6734, 8),
        (0x002F6750, 12),
        (0x002F6770, 8),
        (0x002F6804, 4),
        (0x002F714C, 12),
        (0x002F71DE, 20),
        (0x002F7213, 12),
        (0x002F726C, 12),
    ] {
        let seen_cb = Arc::clone(&seen_dsound);
        dispatch.register_native_va(
            va,
            format!("dsound::sub_{va:08x}"),
            Arc::new(move |ctx, mem, _| {
                if let Ok(mut s) = seen_cb.lock()
                    && s.insert(va)
                {
                    let caller = b3_runtime::read_ret_addr(ctx, mem).unwrap_or(0);
                    eprintln!(
                        "TRACE DSOUND_HIT {va:#010X} stdcall({stack_bytes}) caller={caller:#010X}"
                    );
                }
                b3_runtime::return_with_abi(
                    ctx,
                    mem,
                    b3_runtime::Abi::Stdcall { stack_bytes },
                    0,
                )?;
                Ok(())
            }),
        );
    }
    assert!(
        dispatch.bind_va_to_symbol(0x002F7479, "dsound::DirectSoundCreateStream"),
        "dsound::DirectSoundCreateStream shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F6110, "dsound::IDirectSoundStream_SetMixBins"),
        "dsound::IDirectSoundStream_SetMixBins shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F6770, "dsound::IDirectSoundStream_SetFormat"),
        "dsound::IDirectSoundStream_SetFormat shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F575B, "dsound::IDirectSoundStream_Pause"),
        "dsound::IDirectSoundStream_Pause shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F7128, "dsound::IDirectSound_CreateSoundBuffer"),
        "dsound::IDirectSound_CreateSoundBuffer shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F6750, "dsound::IDirectSoundBuffer_SetBufferData"),
        "dsound::IDirectSoundBuffer_SetBufferData shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F6734, "dsound::IDirectSoundBuffer_SetFormat"),
        "dsound::IDirectSoundBuffer_SetFormat shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F60F0, "dsound::IDirectSoundBuffer_SetPlayRegion"),
        "dsound::IDirectSoundBuffer_SetPlayRegion shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F56D4, "dsound::IDirectSoundBuffer_SetLoopRegion"),
        "dsound::IDirectSoundBuffer_SetLoopRegion shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F5730, "dsound::IDirectSoundBuffer_SetCurrentPosition"),
        "dsound::IDirectSoundBuffer_SetCurrentPosition shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F563C, "dsound::IDirectSoundBuffer_SetVolume"),
        "dsound::IDirectSoundBuffer_SetVolume shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F6038, "dsound::IDirectSoundBuffer_SetFrequency"),
        "dsound::IDirectSoundBuffer_SetFrequency shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F5620, "dsound::IDirectSoundBuffer_SetHeadroom"),
        "dsound::IDirectSoundBuffer_SetHeadroom shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F4217, "dsound::IDirectSoundBuffer_Release"),
        "dsound::IDirectSoundBuffer_Release shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F5674, "dsound::IDirectSoundBuffer_Play"),
        "dsound::IDirectSoundBuffer_Play shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F56B0, "dsound::IDirectSoundBuffer_StopEx"),
        "dsound::IDirectSoundBuffer_StopEx shim not registered"
    );
    dispatch.register_native_va(
        0x002F6C30,
        "dsound::IDirectSound_CommitDeferredSettings",
        Arc::new(|ctx, mem, _| {
            eprintln!("TRACE dsound::CommitDeferredSettings()");
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x002F556A,
        "dsound::IDirectSound_SetEffectData",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 24 }, 0)?;
            Ok(())
        }),
    );
    // HLE DirectSound 3D listener setters called right after DirectSoundCreate.
    dispatch.register_native_va(
        0x002F7170,
        "dsound::IDirectSound_SetDistanceFactor",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 12 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x002F7237,
        "dsound::IDirectSound_SetPosition",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 20 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x002F7194,
        "dsound::IDirectSound_SetOrientation",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 32 }, 0)?;
            Ok(())
        }),
    );
    // HLE DirectSoundUseFullHRTF (0x002F422D) -> S_OK.
    dispatch.register_native_va(
        0x002F422D,
        "dsound::DirectSoundUseFullHRTF",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    // HLE DirectSoundCreate (0x002F7432) -> b3-xbox-dsound.
    assert!(
        dispatch.bind_va_to_symbol(0x7F10_0010, "dsound::DirectSoundCreate"),
        "dsound::DirectSoundCreate shim not registered"
    );
    dispatch.register_native_va(
        0x002F7432,
        "dsound::DirectSoundCreate_trace",
        Arc::new(|ctx, mem, table| {
            let pp_ds = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            let caller = b3_runtime::read_ret_addr(ctx, mem)?;
            let res = table.call(ctx, mem, 0x7F10_0010);
            let p_ds = if pp_ds != 0 {
                mem.read_u32(pp_ds).unwrap_or(0)
            } else {
                0
            };
            eprintln!(
                "TRACE dsound::DirectSoundCreate(pp_ds={pp_ds:#010X}) -> p_ds={p_ds:#010X} caller={caller:#010X}"
            );
            res
        }),
    );
    // HLE XNetStartup (0x00339722) & WSAStartup (0x00339739): offline loopback (no Xbox Live).
    dispatch.register_native_va(
        0x00339722,
        "xnet::XNetStartup",
        Arc::new(|ctx, mem, _| {
            eprintln!("TRACE xnet::XNetStartup() -> 0 (offline)");
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x00339739,
        "xnet::WSAStartup",
        Arc::new(|ctx, mem, _| {
            let ver = b3_runtime::read_stack_arg(ctx, mem, 0)? as u16;
            let p_wsa = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            if p_wsa != 0 {
                mem.write_u16(p_wsa, ver)?;
                mem.write_u16(p_wsa.wrapping_add(2), 0x0202)?;
            }
            eprintln!("TRACE xnet::WSAStartup(ver={ver:#x}) -> 0 (offline)");
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );
    // D3DDevice_GetDisplayFieldStatus (0x0034E0A0): advance VBlankCount at 60 Hz
    // from a monotonic clock so XMV frame pacing progresses in real time.
    let vblank_epoch = std::time::Instant::now();
    dispatch.register_native_va(
        0x0034E0A0,
        "d3d8::GetDisplayFieldStatus_60hz",
        Arc::new(move |ctx, mem, _| {
            let p_status = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let vblank = (vblank_epoch.elapsed().as_secs_f64() * 60.0) as u32;
            if p_status != 0 {
                mem.write_u32(p_status, 3)?; // progressive field status
                mem.write_u32(p_status.wrapping_add(4), vblank)?;
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );
    // RtlFreeHeap __SEH_finally (0x001D6063): in the lifted code, ebx can be 0 when
    // entering this funclet even though [ebp-0x24] holds the saved hHeap pointer.
    dispatch.register_native_va(
        0x001D6063,
        "heap::RtlFreeHeap_finally_fix",
        Arc::new(|ctx, mem, table| {
            let locked = mem.read_u8(ctx.ebp.wrapping_sub(0x19)).unwrap_or(0);
            if locked != 0 {
                let heap = if ctx.ebx != 0 {
                    ctx.ebx
                } else {
                    mem.read_u32(ctx.ebp.wrapping_sub(0x24)).unwrap_or(0)
                };
                if heap != 0 {
                    let cs = mem.read_u32(heap.wrapping_add(0x580)).unwrap_or(0);
                    let leave_fn = mem.read_u32(0x0036B87C).unwrap_or(0);
                    if cs != 0 && leave_fn != 0 {
                        let _ = table.call_guest(
                            ctx,
                            mem,
                            b3_runtime::Abi::Stdcall { stack_bytes: 4 },
                            leave_fn,
                            &[cs],
                        );
                    }
                }
            }
            ctx.eip = ctx.pop32(mem)?;
            Ok(())
        }),
    );
    // Register opt-level=3 XMV/WMV2 decoder functions over b3-lifted-1d's opt-level=0 copies.
    (entrypoints.register_xmv)(dispatch);
    // Optional perf timer on XMVDecoder_GetNextFrame (0x002CCB1C) when B3_PERF=1.
    if let Some(get_next_frame) = entrypoints.xmv_get_next_frame {
        dispatch.register_native_va(
            0x002CCB1C,
            "xmv::GetNextFrame_perf",
            Arc::new(move |ctx, mem, table| {
                let t0 = std::time::Instant::now();
                get_next_frame(ctx, mem, table)?;
                if std::env::var_os("B3_PERF").is_some() {
                    use std::sync::atomic::{AtomicU64, Ordering};
                    static SUM_US: AtomicU64 = AtomicU64::new(0);
                    static MAX_US: AtomicU64 = AtomicU64::new(0);
                    static CNT: AtomicU64 = AtomicU64::new(0);
                    let us = t0.elapsed().as_micros() as u64;
                    SUM_US.fetch_add(us, Ordering::Relaxed);
                    MAX_US.fetch_max(us, Ordering::Relaxed);
                    let c = CNT.fetch_add(1, Ordering::Relaxed) + 1;
                    if c % 30 == 0 {
                        let avg_ms = SUM_US.swap(0, Ordering::Relaxed) as f64 / 30_000.0;
                        let max_ms = MAX_US.swap(0, Ordering::Relaxed) as f64 / 1_000.0;
                        eprintln!("PERF XMV_GetNextFrame c={c} avg={avg_ms:.2}ms max={max_ms:.2}ms");
                    }
                }
                Ok(())
            }),
        );
    }
    // ConvertYUVToSurface (0x002CDC6D): fast pure-Rust I420 -> LinearA8R8G8B8 converter
    // writing straight to physical surf_data (avoiding the slow lifted 76,800-dispatch
    // MMX loop and the 0xF000_0000 write-combining alias mirror copy).
    let yuv_fallback = entrypoints.xmv_convert_yuv_fallback;
    dispatch.register_native_va(
        0x002CDC6D,
        "xmv::ConvertYUVToSurface_fast",
        Arc::new(move |ctx, mem, table| {
            let p_dec = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let p_surf = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            let w = mem.read_u32(p_dec.wrapping_add(0x40)).unwrap_or(0) as usize;
            let h = mem.read_u32(p_dec.wrapping_add(0x44)).unwrap_or(0) as usize;
            let p_y = mem.read_u32(p_dec.wrapping_add(0xEC)).unwrap_or(0);
            let p_u = mem.read_u32(p_dec.wrapping_add(0xF0)).unwrap_or(0);
            let p_v = mem.read_u32(p_dec.wrapping_add(0xF4)).unwrap_or(0);
            let surf_data = mem.read_u32(p_surf.wrapping_add(0x04)).unwrap_or(0);
            let surf_fmt = ((mem.read_u32(p_surf.wrapping_add(0x0C)).unwrap_or(0) >> 8) & 0xFF) as u8;

            if surf_fmt == 0x12
                && surf_data != 0
                && p_y != 0
                && p_u != 0
                && p_v != 0
                && w > 0
                && h > 0
                && (w & 1) == 0
                && (h & 1) == 0
            {
                let y_len = w.saturating_mul(h);
                let uv_w = w / 2;
                let uv_h = h / 2;
                let uv_len = uv_w.saturating_mul(uv_h);
                let out_len = y_len.saturating_mul(4);

                thread_local! {
                    static YUV_BUF: std::cell::RefCell<(Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>)> =
                        const { std::cell::RefCell::new((Vec::new(), Vec::new(), Vec::new(), Vec::new())) };
                }

                let ok = YUV_BUF.with(|cell| {
                    let (y_buf, u_buf, v_buf, out_buf) = &mut *cell.borrow_mut();
                    if y_buf.len() != y_len {
                        y_buf.resize(y_len, 0);
                    }
                    if u_buf.len() != uv_len {
                        u_buf.resize(uv_len, 0);
                    }
                    if v_buf.len() != uv_len {
                        v_buf.resize(uv_len, 0);
                    }
                    if out_buf.len() != out_len {
                        out_buf.resize(out_len, 0);
                    }

                    if mem.read_bytes(p_y, y_buf).is_err()
                        || mem.read_bytes(p_u, u_buf).is_err()
                        || mem.read_bytes(p_v, v_buf).is_err()
                    {
                        return false;
                    }

                    for row in 0..h {
                        let y_row = &y_buf[row * w..(row + 1) * w];
                        let uv_row_off = (row / 2) * uv_w;
                        let u_row = &u_buf[uv_row_off..uv_row_off + uv_w];
                        let v_row = &v_buf[uv_row_off..uv_row_off + uv_w];
                        let dst_row = &mut out_buf[row * w * 4..(row + 1) * w * 4];
                        for col in 0..uv_w {
                            let u = u_row[col] as i32 - 128;
                            let v = v_row[col] as i32 - 128;
                            let r_off = 409 * v + 128;
                            let g_off = -100 * u - 208 * v + 128;
                            let b_off = 516 * u + 128;

                            let y0 = 298 * (y_row[col * 2] as i32 - 16);
                            let o0 = col * 8;
                            dst_row[o0] = ((y0 + b_off) >> 8).clamp(0, 255) as u8;
                            dst_row[o0 + 1] = ((y0 + g_off) >> 8).clamp(0, 255) as u8;
                            dst_row[o0 + 2] = ((y0 + r_off) >> 8).clamp(0, 255) as u8;
                            dst_row[o0 + 3] = 255;

                            let y1 = 298 * (y_row[col * 2 + 1] as i32 - 16);
                            dst_row[o0 + 4] = ((y1 + b_off) >> 8).clamp(0, 255) as u8;
                            dst_row[o0 + 5] = ((y1 + g_off) >> 8).clamp(0, 255) as u8;
                            dst_row[o0 + 6] = ((y1 + r_off) >> 8).clamp(0, 255) as u8;
                            dst_row[o0 + 7] = 255;
                        }
                    }

                    mem.write_bytes(surf_data, out_buf).is_ok()
                });

                if ok {
                    b3_runtime::return_with_abi(
                        ctx,
                        mem,
                        b3_runtime::Abi::Stdcall { stack_bytes: 8 },
                        0,
                    )?;
                    return Ok(());
                }
            }

            // Fallback for non-LinearA8R8G8B8 formats.
            if let Some(fallback) = yuv_fallback {
                fallback(ctx, mem, table)?;
            } else {
                b3_runtime::return_with_abi(
                    ctx,
                    mem,
                    b3_runtime::Abi::Stdcall { stack_bytes: 8 },
                    0,
                )?;
                return Ok(());
            }
            let byte_len = w.saturating_mul(h).saturating_mul(4);
            if surf_data != 0 && byte_len > 0 {
                let wc_va = surf_data | 0xF000_0000;
                thread_local! {
                    static MIRROR_BUF: std::cell::RefCell<Vec<u8>> =
                        const { std::cell::RefCell::new(Vec::new()) };
                }
                MIRROR_BUF.with(|cell| {
                    let mut bytes = cell.borrow_mut();
                    if bytes.len() != byte_len {
                        bytes.resize(byte_len, 0);
                    }
                    if mem.read_bytes(wc_va, &mut bytes).is_ok() {
                        let _ = mem.write_bytes(surf_data, &bytes);
                    }
                });
            }
            Ok(())
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x002F574C, "dsound::IDirectSoundStream_SetVolume"),
        "dsound::IDirectSoundStream_SetVolume shim not registered"
    );
    // Override sub_001CEF10 (stream volume linear -> millibels) to work around the
    // pre-fix FXCH ST(1) no-op in already-generated shard b3-lifted-06.
    dispatch.register_native_va(
        0x001CEF10,
        "audio::stream_update_volume_001cef10",
        Arc::new(|ctx, mem, table| {
            let esi = ctx.esi;
            let idx = mem.read_u8(esi.wrapping_add(0x2E)).unwrap_or(0) as u32;
            let bus_vol = f32::from_bits(
                mem.read_u32(idx.wrapping_mul(8).wrapping_add(0x004A1BEC))
                    .unwrap_or(0),
            );
            let stream_vol = f32::from_bits(mem.read_u32(esi.wrapping_add(0x21C)).unwrap_or(0));
            let vol = (bus_vol * stream_vol) as f64;
            let min_vol = f64::from_bits(mem.read_u64(0x003B1910).unwrap_or(0));
            let mb: i32 = if vol <= min_vol || vol <= 0.0 {
                -10_000
            } else {
                (2000.0 * vol.log10()).round().clamp(-10_000.0, 0.0) as i32
            };
            ctx.eax = mb as u32;
            let flags = mem.read_u8(esi.wrapping_add(0x28)).unwrap_or(0);
            if (flags & 1) == 0 {
                let p_stream = mem.read_u32(esi.wrapping_add(0x248)).unwrap_or(0);
                if p_stream != 0 {
                    let _ = table.call_guest(
                        ctx,
                        mem,
                        b3_runtime::Abi::Stdcall { stack_bytes: 8 },
                        0x002F574C,
                        &[p_stream, mb as u32],
                    );
                }
            }
            ctx.eip = ctx.pop32(mem)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x00301023,
        "dsound::XFileMediaObject_GetStatus",
        Arc::new(|ctx, mem, _| {
            let _p_xmo = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let pdw_status = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            let caller = b3_runtime::read_ret_addr(ctx, mem)?;
            if pdw_status != 0 {
                let status = if caller == 0x001CE7C7 || caller == 0x001CEB33 || caller == 0x00155A2E
                {
                    2u32
                } else {
                    0u32
                };
                mem.write_u32(pdw_status, status)?;
            }
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x0033BB1C,
        "xnet::sub_0033bb1c",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x0033E4DF,
        "xnet::CXn_DoWork",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Thiscall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x002004B0,
        "rw::sub_002004b0",
        Arc::new(|ctx, mem, table| {
            // Reconstructed exact logic for 0x002004B0 (skipped by CFG discovery due to jump table at 0x0020052C).
            let esi = ctx.eax;
            let ty = mem.read_u32(esi.wrapping_add(8))?;
            let res = match ty {
                2 => 9u32,
                3 => 2u32,
                4 | 5 | 6 => {
                    let saved_eip = ctx.eip;
                    ctx.eax = esi;
                    ctx.push32(mem, saved_eip)?;
                    table.call(ctx, mem, 0x00200340)?;
                    let edi = ctx.eax;
                    ctx.ecx = esi;
                    ctx.push32(mem, saved_eip)?;
                    table.call(ctx, mem, 0x00200470)?;
                    let eax = ctx.eax;
                    let mode = mem.read_u32(esi.wrapping_add(0x38))?;
                    let r = match mode {
                        3 => {
                            if (eax == 5 || eax == 3) && edi == 5 {
                                edi
                            } else {
                                4
                            }
                        }
                        _ => edi,
                    };
                    ctx.eip = saved_eip;
                    r
                }
                _ => 0u32,
            };
            ctx.eax = res;
            ctx.eip = ctx.pop32(mem)?;
            Ok(())
        }),
    );
    dispatch.register_native_va(
        0x0020A3F0,
        "diag::audio_load_0020a3f0",
        Arc::new(|ctx, mem, _| {
            let fname = if ctx.eax != 0 {
                mem.read_cstring(ctx.eax, 128).unwrap_or_default()
            } else {
                "0x0036ea38".to_string()
            };
            eprintln!("TRACE audio_load_0020a3f0(fname={fname:?}) -> OK (HLE DSP)");
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Cdecl, 1)?;
            Ok(())
        }),
    );
    // HLE DirectSound CMcpxApu::Initialize (0x002FE3D7): skips raw MCPX APU MMIO init, returns S_OK (0).
    dispatch.register_native_va(
        0x002FE3D7,
        "dsound::CMcpxApu_Initialize",
        Arc::new(|ctx, mem, _| {
            eprintln!("TRACE dsound::CMcpxApu_Initialize() -> S_OK");
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );
    // HLE XInitDevices (0x00363D8A): XPP USB stack is replaced by SDL_Gamepad via b3-xbox-xpp.
    dispatch.register_native_va(
        0x00363D8A,
        "xpp::XInitDevices",
        Arc::new(|ctx, mem, _| {
            eprintln!("TRACE XInitDevices()");
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x00363DB1, "xpp::XGetDeviceChanges"),
        "xpp::XGetDeviceChanges shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x00363C24, "xpp::XInputOpen"),
        "xpp::XInputOpen shim not registered"
    );
    dispatch.register_native_va(
        0x00363C7A,
        "xpp::XInputClose",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );
    assert!(
        dispatch.bind_va_to_symbol(0x00363C86, "xpp::XInputGetState"),
        "xpp::XInputGetState shim not registered"
    );
    assert!(
        dispatch.bind_va_to_symbol(0x00363CF9, "xpp::XInputSetState"),
        "xpp::XInputSetState shim not registered"
    );
    // HLE XGetDiskSectorSizeA (0x001CFDD0): DVD (D:\) = 2048 bytes, HDD (T:\, Z:\) = 512 bytes.
    dispatch.register_native_va(
        0x001CFDD0,
        "xapi::XGetDiskSectorSizeA",
        Arc::new(|ctx, mem, _| {
            let root_va = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let root = if root_va != 0 {
                mem.read_cstring(root_va, 32).unwrap_or_default()
            } else {
                String::new()
            };
            let sector_size = if root.to_ascii_lowercase().starts_with("d:") {
                2048u32
            } else {
                512u32
            };
            eprintln!("TRACE XGetDiskSectorSizeA({root:?}) -> {sector_size}");
            b3_runtime::return_with_abi(
                ctx,
                mem,
                b3_runtime::Abi::Stdcall { stack_bytes: 4 },
                sector_size,
            )?;
            Ok(())
        }),
    );
    // HLE XMountUtilityDrive (0x001CFCCB): Z:\ is already backed by host target/xbox-fs/Z.
    dispatch.register_native_va(
        0x001CFCCB,
        "xapi::XMountUtilityDrive",
        Arc::new(|ctx, mem, _| {
            b3_runtime::return_with_abi(ctx, mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, 1)?;
            Ok(())
        }),
    );
    // Quick boot diagnostic hook on XDK startup error handler 0x001D2E6F.
    dispatch.register_native_va(
        0x001D2E6F,
        "diag::fatal_error_001d2e6f",
        Arc::new(|ctx, mem, _| {
            let a0 = b3_runtime::read_stack_arg(ctx, mem, 0)?;
            let a1 = b3_runtime::read_stack_arg(ctx, mem, 1)?;
            let a2 = b3_runtime::read_stack_arg(ctx, mem, 2)?;
            let caller = b3_runtime::read_ret_addr(ctx, mem)?;
            let s_2f8 = mem.read_cstring(0x003c02f8, 64).unwrap_or_default();
            let s_2f0 = mem.read_cstring(0x003c02f0, 64).unwrap_or_default();
            let err_d94 = mem.read_u32(0x00754D94).unwrap_or(0);
            eprintln!(
                "DIAG fatal_error(0x001D2E6F) caller={caller:#010X} args=({a0:#x}, {a1:#x}, {a2:#x}) err_754D94={err_d94:#010X} s2f8={s_2f8:?} s2f0={s_2f0:?}"
            );
            Err(ExecTrap::Halted { exit_code: a0 as i32 })
        }),
    );
}
