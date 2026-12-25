//! Xbox kernel timers, AV/display mode, RTL string/exception helpers, pool
//! allocation, and offline network stubs.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use b3_runtime::{
    Abi, DispatchTable, ExecTrap, PagePerm, SymbolManifest, read_stack_arg, return_with_abi,
};

use crate::state::{
    NTSTATUS_INVALID_HANDLE, NTSTATUS_INVALID_PARAMETER, NTSTATUS_NO_MEMORY,
    NTSTATUS_OBJECT_NAME_NOT_FOUND, NTSTATUS_SUCCESS, XboxKernelState,
};

/// Xbox ACPI performance counter frequency in Hz (3.375 MHz).
pub const XBOX_PERF_FREQ_HZ: u64 = 3_375_000;

/// SMC tray state value indicating a closed tray with a game disc present.
pub const SMC_TRAY_CLOSED_MEDIA: u32 = 0x60;

/// Number of 100-nanosecond intervals between 1601-01-01 (FILETIME epoch) and 1970-01-01 (Unix epoch).
const FILETIME_UNIX_EPOCH_OFFSET: u64 = 116_444_736_000_000_000;

/// NTSTATUS indicating the output buffer was too small.
const NTSTATUS_BUFFER_TOO_SMALL: u32 = 0xC000_0023;
/// NTSTATUS indicating access was denied.
const NTSTATUS_ACCESS_DENIED: u32 = 0xC000_0022;
/// NTSTATUS indicating no such file exists.
const NTSTATUS_NO_SUCH_FILE: u32 = 0xC000_000F;
/// NTSTATUS indicating an object name collision.
const NTSTATUS_OBJECT_NAME_COLLISION: u32 = 0xC000_0035;
/// NTSTATUS indicating end of file.
const NTSTATUS_END_OF_FILE: u32 = 0xC000_0011;

/// Maximum bytes scanned when computing an ANSI string length in guest memory.
const MAX_ANSI_LEN: usize = u16::MAX as usize - 1;

/// Default alignment for pool allocations.
const POOL_ALLOC_ALIGN: u32 = 16;

// Kernel export ordinals handled in this module.
const ORD_AV_GET_SAVED_DATA_ADDRESS: u16 = 1;
const ORD_AV_SEND_TV_ENCODER_OPTION: u16 = 2;
const ORD_AV_SET_SAVED_DATA_ADDRESS: u16 = 3;
const ORD_AV_SET_DISPLAY_MODE: u16 = 4;
const ORD_DBG_PRINT: u16 = 8;
const ORD_EX_ALLOCATE_POOL: u16 = 14;
const ORD_EX_ALLOCATE_POOL_WITH_TAG: u16 = 15;
const ORD_EX_FREE_POOL: u16 = 17;
const ORD_HAL_RETURN_TO_FIRMWARE: u16 = 40;
const ORD_HAL_READ_SMC_TRAY_STATE: u16 = 49;
const ORD_KE_QUERY_PERFORMANCE_COUNTER: u16 = 126;
const ORD_KE_QUERY_PERFORMANCE_FREQUENCY: u16 = 127;
const ORD_KE_QUERY_SYSTEM_TIME: u16 = 128;
const ORD_PHY_GET_LINK_STATE: u16 = 252;
const ORD_RTL_ANSI_STRING_TO_UNICODE_STRING: u16 = 260;
const ORD_RTL_FREE_UNICODE_STRING: u16 = 286;
const ORD_RTL_INIT_ANSI_STRING: u16 = 289;
const ORD_RTL_NT_STATUS_TO_DOS_ERROR: u16 = 301;
const ORD_RTL_UNICODE_STRING_TO_ANSI_STRING: u16 = 308;
const ORD_RTL_UNWIND: u16 = 312;

/// Minimal pure-Rust FIPS 180-4 SHA-1 implementation for Xbox `XcSHA*` savegame signing.
#[derive(Clone)]
struct Sha1State {
    h: [u32; 5],
    buf: Vec<u8>,
    total_len: u64,
}

impl Sha1State {
    fn new() -> Self {
        Self {
            h: [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0],
            buf: Vec::with_capacity(64),
            total_len: 0,
        }
    }

    fn compress(h: &mut [u32; 5], block: &[u8]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    fn update(&mut self, data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        self.buf.extend_from_slice(data);
        while self.buf.len() >= 64 {
            let block: Vec<u8> = self.buf.drain(..64).collect();
            Self::compress(&mut self.h, &block);
        }
    }

    fn finalize(mut self) -> [u8; 20] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf.push(0x80);
        while self.buf.len() % 64 != 56 {
            self.buf.push(0);
        }
        self.buf.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in self.buf.chunks_exact(64) {
            Self::compress(&mut self.h, chunk);
        }
        let mut out = [0u8; 20];
        for (i, word) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

/// Registers timer, HAL, AV/display, pool, RTL, and PHY link-state kernel
/// ordinal handlers into `table`.
pub fn register(table: &mut DispatchTable, kernel: Arc<XboxKernelState>) {
    // XeLoadSection (327): stdcall(1) = 4 bytes (PXBEIMAGE_SECTION Section)
    table.register_native_symbol(
        "xboxkrnl::ordinal_327",
        Arc::new(move |ctx, mem, _table| {
            let section_va = read_stack_arg(ctx, mem, 0)?;
            if section_va != 0 {
                // Reference count sits at +0x18 (head/tail ref pointers at +0x18/+0x1C on XBE section headers).
                let count = mem.read_u16(section_va.wrapping_add(0x28)).unwrap_or(0);
                let _ = mem.write_u16(section_va.wrapping_add(0x28), count.saturating_add(1));
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, NTSTATUS_SUCCESS)?;
            Ok(())
        }),
    );

    // XeUnloadSection (328): stdcall(1) = 4 bytes (PXBEIMAGE_SECTION Section)
    table.register_native_symbol(
        "xboxkrnl::ordinal_328",
        Arc::new(move |ctx, mem, _table| {
            let section_va = read_stack_arg(ctx, mem, 0)?;
            if section_va != 0 {
                let count = mem.read_u16(section_va.wrapping_add(0x28)).unwrap_or(0);
                let _ = mem.write_u16(section_va.wrapping_add(0x28), count.saturating_sub(1));
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, NTSTATUS_SUCCESS)?;
            Ok(())
        }),
    );

    // XcSHAInit (335): stdcall(1) = 4 bytes (PUCHAR pbSHAContext)
    // XcSHAUpdate (336): stdcall(3) = 12 bytes (PUCHAR pbSHAContext, PUCHAR pbInput, ULONG dwInputLength)
    // XcSHAFinal (337): stdcall(2) = 8 bytes (PUCHAR pbSHAContext, PUCHAR pbDigest)
    // Real FIPS 180-4 SHA-1 state stored in a host map keyed by `pbSHAContext`.
    let sha_states: Arc<std::sync::Mutex<std::collections::HashMap<u32, Sha1State>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    {
        let states = Arc::clone(&sha_states);
        table.register_native_symbol(
            "xboxkrnl::ordinal_335",
            Arc::new(move |ctx, mem, _table| {
                let ctx_va = read_stack_arg(ctx, mem, 0)?;
                if ctx_va != 0 {
                    states.lock().unwrap().insert(ctx_va, Sha1State::new());
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }
    {
        let states = Arc::clone(&sha_states);
        table.register_native_symbol(
            "xboxkrnl::ordinal_336",
            Arc::new(move |ctx, mem, _table| {
                let ctx_va = read_stack_arg(ctx, mem, 0)?;
                let input_va = read_stack_arg(ctx, mem, 1)?;
                let input_len = read_stack_arg(ctx, mem, 2)? as usize;
                if ctx_va != 0 && input_va != 0 && input_len > 0 {
                    let mut buf = vec![0u8; input_len];
                    if mem.read_bytes(input_va, &mut buf).is_ok() {
                        states
                            .lock()
                            .unwrap()
                            .entry(ctx_va)
                            .or_insert_with(Sha1State::new)
                            .update(&buf);
                    }
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, 0)?;
                Ok(())
            }),
        );
    }
    {
        let states = Arc::clone(&sha_states);
        table.register_native_symbol(
            "xboxkrnl::ordinal_337",
            Arc::new(move |ctx, mem, _table| {
                let ctx_va = read_stack_arg(ctx, mem, 0)?;
                let digest_va = read_stack_arg(ctx, mem, 1)?;
                let digest = states
                    .lock()
                    .unwrap()
                    .remove(&ctx_va)
                    .unwrap_or_else(Sha1State::new)
                    .finalize();
                if digest_va != 0 {
                    let _ = mem.write_bytes(digest_va, &digest);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 0)?;
                Ok(())
            }),
        );
    }

    // RtlEqualString (279): stdcall(3) = 12 bytes
    // (const STRING *String1, const STRING *String2, BOOLEAN CaseInSensitive) -> BOOLEAN
    table.register_native_symbol(
        "xboxkrnl::ordinal_279",
        Arc::new(move |ctx, mem, _table| {
            let s1_va = read_stack_arg(ctx, mem, 0)?;
            let s2_va = read_stack_arg(ctx, mem, 1)?;
            let case_insensitive = (read_stack_arg(ctx, mem, 2)? & 0xFF) != 0;
            let equal = if s1_va == 0 || s2_va == 0 {
                s1_va == s2_va
            } else {
                let len1 = mem.read_u16(s1_va)? as usize;
                let buf1 = mem.read_u32(s1_va.wrapping_add(4))?;
                let len2 = mem.read_u16(s2_va)? as usize;
                let buf2 = mem.read_u32(s2_va.wrapping_add(4))?;
                if len1 != len2 {
                    false
                } else if len1 == 0 {
                    true
                } else if buf1 == 0 || buf2 == 0 {
                    buf1 == buf2
                } else {
                    let mut b1 = vec![0u8; len1];
                    let mut b2 = vec![0u8; len2];
                    mem.read_bytes(buf1, &mut b1)?;
                    mem.read_bytes(buf2, &mut b2)?;
                    if case_insensitive {
                        b1.iter()
                            .zip(b2.iter())
                            .all(|(a, b)| a.to_ascii_lowercase() == b.to_ascii_lowercase())
                    } else {
                        b1 == b2
                    }
                }
            };
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, u32::from(equal))?;
            Ok(())
        }),
    );

    // KeSetTimer (149): stdcall(4) = 16 bytes
    // (PKTIMER Timer, LARGE_INTEGER DueTime, PKDPC Dpc)
    table.register_native_symbol(
        "xboxkrnl::ordinal_149",
        Arc::new(move |ctx, mem, _table| {
            let _timer_va = read_stack_arg(ctx, mem, 0)?;
            let _due_lo = read_stack_arg(ctx, mem, 1)?;
            let _due_hi = read_stack_arg(ctx, mem, 2)?;
            let _dpc_va = read_stack_arg(ctx, mem, 3)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, 0)?;
            Ok(())
        }),
    );

    // KeSetTimerEx (150): stdcall(5) = 20 bytes
    table.register_native_symbol(
        "xboxkrnl::ordinal_150",
        Arc::new(move |ctx, mem, _table| {
            let _timer_va = read_stack_arg(ctx, mem, 0)?;
            let _due_lo = read_stack_arg(ctx, mem, 1)?;
            let _due_hi = read_stack_arg(ctx, mem, 2)?;
            let _period = read_stack_arg(ctx, mem, 3)?;
            let _dpc_va = read_stack_arg(ctx, mem, 4)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 20 }, 0)?;
            Ok(())
        }),
    );

    // KeCancelTimer (97): stdcall(1) = 4 bytes
    table.register_native_symbol(
        "xboxkrnl::ordinal_97",
        Arc::new(move |ctx, mem, _table| {
            let _timer_va = read_stack_arg(ctx, mem, 0)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );

    // ExQueryNonVolatileSetting (24): stdcall(5) = 20 bytes
    // (ULONG ValueIndex, PULONG Type, PVOID Value, ULONG ValueLength, PULONG ResultLength)
    table.register_native_symbol(
        "xboxkrnl::ordinal_24",
        Arc::new(move |ctx, mem, _table| {
            let value_index = read_stack_arg(ctx, mem, 0)?;
            let type_ptr = read_stack_arg(ctx, mem, 1)?;
            let value_ptr = read_stack_arg(ctx, mem, 2)?;
            let value_len = read_stack_arg(ctx, mem, 3)?;
            let result_len_ptr = read_stack_arg(ctx, mem, 4)?;
            let val: u32 = match value_index {
                0x0007 => 1,          // XC_LANGUAGE = English
                0x0008 => 0x00400100, // XC_VIDEO_FLAGS = NTSC-M 480i/p 4:3
                0x0009 => 0,          // XC_AUDIO_FLAGS = Stereo
                0x0101 => 1,          // XC_FACTORY_AV_REGION = NTSC-M
                0x0102 => 1,          // XC_FACTORY_GAME_REGION = North America
                0x0103 => 0,          // XC_FACTORY_VIDEO_STANDARD = NTSC-M
                _ => 0,
            };
            if type_ptr != 0 {
                mem.write_u32(type_ptr, 4)?; // REG_DWORD
            }
            if value_ptr != 0 && value_len >= 4 {
                mem.write_u32(value_ptr, val)?;
            }
            if result_len_ptr != 0 {
                mem.write_u32(result_len_ptr, value_len.min(4))?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 20 }, NTSTATUS_SUCCESS)?;
            Ok(())
        }),
    );

    // KfRaiseIrql (160): fastcall (KIRQL in CL, 0 stack bytes) -> old KIRQL
    table.register_native_symbol(
        "xboxkrnl::ordinal_160",
        Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
            Ok(())
        }),
    );

    // KfLowerIrql (161): fastcall (KIRQL in CL, 0 stack bytes) -> void
    table.register_native_symbol(
        "xboxkrnl::ordinal_161",
        Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
            Ok(())
        }),
    );

    // KeGetCurrentIrql (103): stdcall(0) -> KIRQL
    table.register_native_symbol(
        "xboxkrnl::ordinal_103",
        Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );

    // KeRaiseIrqlToDpcLevel (129): stdcall(0) -> old KIRQL
    table.register_native_symbol(
        "xboxkrnl::ordinal_129",
        Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );

    // KeRaiseIrqlToSynchLevel (130): stdcall(0) -> old KIRQL
    table.register_native_symbol(
        "xboxkrnl::ordinal_130",
        Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 0 }, 0)?;
            Ok(())
        }),
    );

    // KeQueryBasePriorityThread (124): stdcall(1) = 4 bytes -> LONG
    table.register_native_symbol(
        "xboxkrnl::ordinal_124",
        Arc::new(move |ctx, mem, _table| {
            let _thread_va = read_stack_arg(ctx, mem, 0)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );

    // KeSetBasePriorityThread (143): stdcall(2) = 8 bytes -> LONG
    table.register_native_symbol(
        "xboxkrnl::ordinal_143",
        Arc::new(move |ctx, mem, _table| {
            let _thread_va = read_stack_arg(ctx, mem, 0)?;
            let _increment = read_stack_arg(ctx, mem, 1)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );

    // KeSetDisableBoostThread (144): stdcall(2) = 8 bytes -> BOOLEAN
    table.register_native_symbol(
        "xboxkrnl::ordinal_144",
        Arc::new(move |ctx, mem, _table| {
            let _thread_va = read_stack_arg(ctx, mem, 0)?;
            let _disable = read_stack_arg(ctx, mem, 1)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );

    // KeSetPriorityThread (148): stdcall(2) = 8 bytes -> KPRIORITY
    table.register_native_symbol(
        "xboxkrnl::ordinal_148",
        Arc::new(move |ctx, mem, _table| {
            let _thread_va = read_stack_arg(ctx, mem, 0)?;
            let _priority = read_stack_arg(ctx, mem, 1)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 8)?;
            Ok(())
        }),
    );

    // KeInitializeInterrupt (109): stdcall(7) = 28 bytes
    table.register_native_symbol(
        "xboxkrnl::ordinal_109",
        Arc::new(move |ctx, mem, _table| {
            let interrupt_va = read_stack_arg(ctx, mem, 0)?;
            let routine_va = read_stack_arg(ctx, mem, 1)?;
            let svc_ctx = read_stack_arg(ctx, mem, 2)?;
            let vector = read_stack_arg(ctx, mem, 3)?;
            let irql = read_stack_arg(ctx, mem, 4)?;
            let mode = read_stack_arg(ctx, mem, 5)?;
            let share = read_stack_arg(ctx, mem, 6)?;
            if interrupt_va != 0 {
                mem.write_u32(interrupt_va, routine_va)?;
                mem.write_u32(interrupt_va.wrapping_add(0x04), svc_ctx)?;
                mem.write_u32(interrupt_va.wrapping_add(0x08), vector)?;
                mem.write_u8(interrupt_va.wrapping_add(0x0C), irql as u8)?;
                mem.write_u8(interrupt_va.wrapping_add(0x0D), mode as u8)?;
                mem.write_u8(interrupt_va.wrapping_add(0x0E), share as u8)?;
                mem.write_u8(interrupt_va.wrapping_add(0x0F), 0)?; // Connected = FALSE
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 28 }, 0)?;
            Ok(())
        }),
    );

    // KeConnectInterrupt (98): stdcall(1) = 4 bytes -> BOOLEAN
    table.register_native_symbol(
        "xboxkrnl::ordinal_98",
        Arc::new(move |ctx, mem, _table| {
            let interrupt_va = read_stack_arg(ctx, mem, 0)?;
            if interrupt_va != 0 {
                let _ = mem.write_u8(interrupt_va.wrapping_add(0x0F), 1);
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 1)?;
            Ok(())
        }),
    );

    // KeDisconnectInterrupt (100): stdcall(1) = 4 bytes -> BOOLEAN
    table.register_native_symbol(
        "xboxkrnl::ordinal_100",
        Arc::new(move |ctx, mem, _table| {
            let interrupt_va = read_stack_arg(ctx, mem, 0)?;
            if interrupt_va != 0 {
                let _ = mem.write_u8(interrupt_va.wrapping_add(0x0F), 0);
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 1)?;
            Ok(())
        }),
    );

    // HalEnableSystemInterrupt (43): stdcall(2) = 8 bytes
    table.register_native_symbol(
        "xboxkrnl::ordinal_43",
        Arc::new(move |ctx, mem, _table| {
            let _level = read_stack_arg(ctx, mem, 0)?;
            let _mode = read_stack_arg(ctx, mem, 1)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );

    // HalDisableSystemInterrupt (39): stdcall(1) = 4 bytes
    table.register_native_symbol(
        "xboxkrnl::ordinal_39",
        Arc::new(move |ctx, mem, _table| {
            let _level = read_stack_arg(ctx, mem, 0)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );

    // HalGetInterruptVector (44): stdcall(2) = 8 bytes
    // (ULONG BusInterruptLevel, PKIRQL Irql) -> ULONG Vector
    table.register_native_symbol(
        "xboxkrnl::ordinal_44",
        Arc::new(move |ctx, mem, _table| {
            let bus_irq = read_stack_arg(ctx, mem, 0)?;
            let irql_ptr = read_stack_arg(ctx, mem, 1)?;
            let irql = 26u8.saturating_sub(bus_irq as u8);
            if irql_ptr != 0 {
                mem.write_u8(irql_ptr, irql)?;
            }
            let vector = 0x30u32.wrapping_add(bus_irq);
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, vector)?;
            Ok(())
        }),
    );

    // HalRegisterShutdownNotification (47): stdcall(2) = 8 bytes
    // (PHAL_SHUTDOWN_REGISTRATION ShutdownRegistration, BOOLEAN Register)
    table.register_native_symbol(
        "xboxkrnl::ordinal_47",
        Arc::new(move |ctx, mem, _table| {
            let _reg_ptr = read_stack_arg(ctx, mem, 0)?;
            let _register = read_stack_arg(ctx, mem, 1)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );

    // KeInitializeDpc (107): stdcall(3) = 12 bytes
    // (PKDPC Dpc, PKDEFERRED_ROUTINE DeferredRoutine, PVOID DeferredContext)
    table.register_native_symbol(
        "xboxkrnl::ordinal_107",
        Arc::new(move |ctx, mem, _table| {
            let dpc_va = read_stack_arg(ctx, mem, 0)?;
            let routine_va = read_stack_arg(ctx, mem, 1)?;
            let deferred_ctx = read_stack_arg(ctx, mem, 2)?;
            if dpc_va != 0 {
                mem.write_u8(dpc_va, 19)?; // DpcObject
                mem.write_u8(dpc_va.wrapping_add(1), 0)?;
                mem.write_u16(dpc_va.wrapping_add(2), 0)?;
                mem.write_u32(dpc_va.wrapping_add(4), 0)?;
                mem.write_u32(dpc_va.wrapping_add(8), 0)?;
                mem.write_u32(dpc_va.wrapping_add(0x0C), routine_va)?;
                mem.write_u32(dpc_va.wrapping_add(0x10), deferred_ctx)?;
                mem.write_u32(dpc_va.wrapping_add(0x14), 0)?;
                mem.write_u32(dpc_va.wrapping_add(0x18), 0)?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, 0)?;
            Ok(())
        }),
    );

    // RtlTimeFieldsToTime (304): stdcall(2) = 8 bytes
    // (PTIME_FIELDS TimeFields, PLARGE_INTEGER Time) -> BOOLEAN
    table.register_native_symbol(
        "xboxkrnl::ordinal_304",
        Arc::new(move |ctx, mem, _table| {
            let fields_ptr = read_stack_arg(ctx, mem, 0)?;
            let time_ptr = read_stack_arg(ctx, mem, 1)?;
            let ok = if fields_ptr != 0 && time_ptr != 0 {
                let year = mem.read_u16(fields_ptr)? as i16 as i64;
                let month = mem.read_u16(fields_ptr.wrapping_add(2))? as i16 as i64;
                let day = mem.read_u16(fields_ptr.wrapping_add(4))? as i16 as i64;
                let hour = mem.read_u16(fields_ptr.wrapping_add(6))? as i16 as i64;
                let min = mem.read_u16(fields_ptr.wrapping_add(8))? as i16 as i64;
                let sec = mem.read_u16(fields_ptr.wrapping_add(10))? as i16 as i64;
                let ms = mem.read_u16(fields_ptr.wrapping_add(12))? as i16 as i64;
                let valid = (1601..=30827).contains(&year)
                    && (1..=12).contains(&month)
                    && (1..=31).contains(&day)
                    && (0..24).contains(&hour)
                    && (0..60).contains(&min)
                    && (0..60).contains(&sec)
                    && (0..1000).contains(&ms);
                if valid {
                    // Howard Hinnant days_from_civil shifted from 1970-01-01 to 1601-01-01 (+134774 days).
                    let y = if month <= 2 { year - 1 } else { year };
                    let era = y.div_euclid(400);
                    let yoe = y - era * 400;
                    let mp = if month > 2 { month - 3 } else { month + 9 };
                    let doy = (153 * mp + 2) / 5 + day - 1;
                    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
                    let unix_days = era * 146_097 + doe - 719_468;
                    let ft_days = unix_days + 134_774;
                    let total_ms = (((ft_days * 24 + hour) * 60 + min) * 60 + sec) * 1000 + ms;
                    let ft = (total_ms.max(0) as u64).saturating_mul(10_000);
                    mem.write_u32(time_ptr, ft as u32)?;
                    mem.write_u32(time_ptr.wrapping_add(4), (ft >> 32) as u32)?;
                    1u32
                } else {
                    0u32
                }
            } else {
                0u32
            };
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, ok)?;
            Ok(())
        }),
    );

    // RtlTimeToTimeFields (305): stdcall(2) = 8 bytes
    // (PLARGE_INTEGER Time, PTIME_FIELDS TimeFields)
    table.register_native_symbol(
        "xboxkrnl::ordinal_305",
        Arc::new(move |ctx, mem, _table| {
            let time_ptr = read_stack_arg(ctx, mem, 0)?;
            let fields_ptr = read_stack_arg(ctx, mem, 1)?;
            if time_ptr != 0 && fields_ptr != 0 {
                let lo = mem.read_u32(time_ptr)? as u64;
                let hi = mem.read_u32(time_ptr.wrapping_add(4))? as u64;
                let ft = lo | (hi << 32);
                let total_ms = ft / 10_000;
                let ms = (total_ms % 1000) as i16;
                let total_secs = total_ms / 1000;
                let sec = (total_secs % 60) as i16;
                let total_mins = total_secs / 60;
                let min = (total_mins % 60) as i16;
                let total_hours = total_mins / 60;
                let hour = (total_hours % 24) as i16;
                let total_days = (total_hours / 24) as i64;
                let weekday = ((total_days + 1) % 7) as i16; // 1601-01-01 was Monday (1)
                // Howard Hinnant civil_from_days shifted from 1601-01-01 to 1970-01-01 (134774 days).
                let z = total_days - 134_774 + 719_468;
                let era = z.div_euclid(146_097);
                let doe = z - era * 146_097;
                let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
                let y = yoe + era * 400;
                let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
                let mp = (5 * doy + 2) / 153;
                let day = (doy - (153 * mp + 2) / 5 + 1) as i16;
                let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as i16;
                let year = (if month <= 2 { y + 1 } else { y }) as i16;
                mem.write_u16(fields_ptr, year as u16)?;
                mem.write_u16(fields_ptr.wrapping_add(2), month as u16)?;
                mem.write_u16(fields_ptr.wrapping_add(4), day as u16)?;
                mem.write_u16(fields_ptr.wrapping_add(6), hour as u16)?;
                mem.write_u16(fields_ptr.wrapping_add(8), min as u16)?;
                mem.write_u16(fields_ptr.wrapping_add(10), sec as u16)?;
                mem.write_u16(fields_ptr.wrapping_add(12), ms as u16)?;
                mem.write_u16(fields_ptr.wrapping_add(14), weekday as u16)?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );

    // KeQueryPerformanceCounter (126): stdcall(0) -> LARGE_INTEGER in EDX:EAX
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_KE_QUERY_PERFORMANCE_COUNTER}"),
            Arc::new(move |ctx, mem, _table| {
                let elapsed = k.start_instant.elapsed();
                let ticks = elapsed
                    .as_secs()
                    .saturating_mul(XBOX_PERF_FREQ_HZ)
                    .saturating_add(
                        u64::from(elapsed.subsec_nanos()).saturating_mul(XBOX_PERF_FREQ_HZ)
                            / 1_000_000_000,
                    );

                let tick_va = k.ke_tick_count_va.load(Ordering::Relaxed);
                if tick_va != 0 {
                    mem.write_u32(tick_va, k.tick_count_ms())?;
                }

                let lo = ticks as u32;
                let hi = (ticks >> 32) as u32;
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 0 }, lo)?;
                ctx.edx = hi;
                Ok(())
            }),
        );
    }

    // KeQueryPerformanceFrequency (127): stdcall(1) = 4 bytes
    // Writes 3_375_000 (u64) to guest pointer argument if non-zero; also returns in EDX:EAX.
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_KE_QUERY_PERFORMANCE_FREQUENCY}"),
        Arc::new(move |ctx, mem, _table| {
            let out_ptr = read_stack_arg(ctx, mem, 0)?;
            if out_ptr != 0 {
                mem.write_u64(out_ptr, XBOX_PERF_FREQ_HZ)?;
            }
            let lo = XBOX_PERF_FREQ_HZ as u32;
            let hi = (XBOX_PERF_FREQ_HZ >> 32) as u32;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, lo)?;
            ctx.edx = hi;
            Ok(())
        }),
    );

    // KeQuerySystemTime (128): stdcall(1) = 4 bytes
    // Writes current 100ns FILETIME ticks (u64) to guest pointer argument.
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_KE_QUERY_SYSTEM_TIME}"),
        Arc::new(move |ctx, mem, _table| {
            let out_ptr = read_stack_arg(ctx, mem, 0)?;
            if out_ptr != 0 {
                let filetime = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|dur| {
                        FILETIME_UNIX_EPOCH_OFFSET
                            .saturating_add(dur.as_secs().saturating_mul(10_000_000))
                            .saturating_add(u64::from(dur.subsec_nanos() / 100))
                    })
                    .unwrap_or(FILETIME_UNIX_EPOCH_OFFSET);
                mem.write_u64(out_ptr, filetime)?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );

    // HalReadSMCTrayState (49): stdcall(2) = 8 bytes
    // (PULONG TrayState, PULONG TrayStateChangeCount) -> NTSTATUS
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_HAL_READ_SMC_TRAY_STATE}"),
        Arc::new(move |ctx, mem, _table| {
            let tray_state_ptr = read_stack_arg(ctx, mem, 0)?;
            let change_count_ptr = read_stack_arg(ctx, mem, 1)?;
            if tray_state_ptr != 0 {
                mem.write_u32(tray_state_ptr, SMC_TRAY_CLOSED_MEDIA)?;
            }
            if change_count_ptr != 0 {
                mem.write_u32(change_count_ptr, 0)?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, NTSTATUS_SUCCESS)?;
            Ok(())
        }),
    );

    // HalReturnToFirmware (40): stdcall(1) = 4 bytes -> halts guest cleanly
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_HAL_RETURN_TO_FIRMWARE}"),
        Arc::new(move |_ctx, _mem, _table| Err(ExecTrap::Halted { exit_code: 0 })),
    );

    // AvGetSavedDataAddress (1): stdcall(0) -> saved framebuffer VA
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_AV_GET_SAVED_DATA_ADDRESS}"),
            Arc::new(move |ctx, mem, _table| {
                let fb_va = k.display_fb_va.load(Ordering::Relaxed);
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 0 }, fb_va)?;
                Ok(())
            }),
        );
    }

    // AvSetSavedDataAddress (3): stdcall(1) = 4 bytes -> stores framebuffer VA
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_AV_SET_SAVED_DATA_ADDRESS}"),
            Arc::new(move |ctx, mem, _table| {
                let fb_va = read_stack_arg(ctx, mem, 0)?;
                k.display_fb_va.store(fb_va, Ordering::Relaxed);
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }

    // AvSendTVEncoderOption (2): stdcall(4) = 16 bytes
    // (RegisterBase, Option, Param, PULONG Result) -> void
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_AV_SEND_TV_ENCODER_OPTION}"),
        Arc::new(move |ctx, mem, _table| {
            let result_ptr = read_stack_arg(ctx, mem, 3)?;
            if result_ptr != 0 {
                mem.write_u32(result_ptr, 0)?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, 0)?;
            Ok(())
        }),
    );

    // AvSetDisplayMode (4): stdcall(6) = 24 bytes
    // (RegisterBase, Step, Mode, Format, Pitch, FrameBuffer) -> ULONG
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_AV_SET_DISPLAY_MODE}"),
            Arc::new(move |ctx, mem, _table| {
                let fb_va = read_stack_arg(ctx, mem, 5)?;
                if fb_va != 0 {
                    k.display_fb_va.store(fb_va, Ordering::Relaxed);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 24 }, NTSTATUS_SUCCESS)?;
                Ok(())
            }),
        );
    }

    // RtlInitAnsiString (289): stdcall(2) = 8 bytes
    // (PANSI_STRING DestinationString, PCSZ SourceString) -> void
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_RTL_INIT_ANSI_STRING}"),
        Arc::new(move |ctx, mem, _table| {
            let dst_va = read_stack_arg(ctx, mem, 0)?;
            let src_va = read_stack_arg(ctx, mem, 1)?;
            if dst_va != 0 {
                if src_va == 0 {
                    mem.write_u16(dst_va, 0)?;
                    mem.write_u16(dst_va + 2, 0)?;
                    mem.write_u32(dst_va + 4, 0)?;
                } else {
                    let s = mem.read_cstring(src_va, MAX_ANSI_LEN)?;
                    let len = s.len().min(MAX_ANSI_LEN) as u16;
                    mem.write_u16(dst_va, len)?;
                    mem.write_u16(dst_va + 2, len.saturating_add(1))?;
                    mem.write_u32(dst_va + 4, src_va)?;
                }
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        }),
    );

    // RtlAnsiStringToUnicodeString (260): stdcall(3) = 12 bytes
    // (PUNICODE_STRING Destination, PCANSI_STRING Source, BOOLEAN AllocateDestinationString) -> NTSTATUS
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_RTL_ANSI_STRING_TO_UNICODE_STRING}"),
            Arc::new(move |ctx, mem, _table| {
                let dst_va = read_stack_arg(ctx, mem, 0)?;
                let src_va = read_stack_arg(ctx, mem, 1)?;
                let allocate = (read_stack_arg(ctx, mem, 2)? & 0xFF) != 0;

                let status = if dst_va == 0 || src_va == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let src_len = mem.read_u16(src_va)? as usize;
                    let src_buf = mem.read_u32(src_va + 4)?;
                    let mut src_bytes = vec![0u8; src_len];
                    if src_len > 0 && src_buf != 0 {
                        mem.read_bytes(src_buf, &mut src_bytes)?;
                    }

                    let byte_len = src_len * 2;
                    let needed = byte_len + 2;

                    if allocate {
                        let Some(buf_va) = k
                            .allocator
                            .lock()
                            .unwrap()
                            .alloc(needed as u32, POOL_ALLOC_ALIGN)
                        else {
                            return_with_abi(
                                ctx,
                                mem,
                                Abi::Stdcall { stack_bytes: 12 },
                                NTSTATUS_NO_MEMORY,
                            )?;
                            return Ok(());
                        };
                        mem.set_permissions(buf_va, needed, PagePerm::READ | PagePerm::WRITE);
                        for (i, &b) in src_bytes.iter().enumerate() {
                            mem.write_u16(buf_va + (i as u32) * 2, u16::from(b))?;
                        }
                        mem.write_u16(buf_va + byte_len as u32, 0)?;
                        mem.write_u16(dst_va, byte_len as u16)?;
                        mem.write_u16(dst_va + 2, needed as u16)?;
                        mem.write_u32(dst_va + 4, buf_va)?;
                        NTSTATUS_SUCCESS
                    } else {
                        let dst_max = mem.read_u16(dst_va + 2)? as usize;
                        let dst_buf = mem.read_u32(dst_va + 4)?;
                        if dst_buf == 0 {
                            NTSTATUS_INVALID_PARAMETER
                        } else if dst_max < byte_len {
                            NTSTATUS_BUFFER_TOO_SMALL
                        } else {
                            for (i, &b) in src_bytes.iter().enumerate() {
                                mem.write_u16(dst_buf + (i as u32) * 2, u16::from(b))?;
                            }
                            if dst_max >= needed {
                                mem.write_u16(dst_buf + byte_len as u32, 0)?;
                            }
                            mem.write_u16(dst_va, byte_len as u16)?;
                            NTSTATUS_SUCCESS
                        }
                    }
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, status)?;
                Ok(())
            }),
        );
    }

    // RtlUnicodeStringToAnsiString (308): stdcall(3) = 12 bytes
    // (PANSI_STRING Destination, PCUNICODE_STRING Source, BOOLEAN AllocateDestinationString) -> NTSTATUS
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_RTL_UNICODE_STRING_TO_ANSI_STRING}"),
            Arc::new(move |ctx, mem, _table| {
                let dst_va = read_stack_arg(ctx, mem, 0)?;
                let src_va = read_stack_arg(ctx, mem, 1)?;
                let allocate = (read_stack_arg(ctx, mem, 2)? & 0xFF) != 0;

                let status = if dst_va == 0 || src_va == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let src_byte_len = mem.read_u16(src_va)? as usize;
                    let src_buf = mem.read_u32(src_va + 4)?;
                    let char_count = src_byte_len / 2;
                    let mut ansi_bytes = Vec::with_capacity(char_count);
                    if char_count > 0 && src_buf != 0 {
                        for i in 0..char_count {
                            let unit = mem.read_u16(src_buf + (i as u32) * 2)?;
                            let b = if unit <= 0xFF { unit as u8 } else { b'?' };
                            ansi_bytes.push(b);
                        }
                    }

                    let needed = char_count + 1;
                    if allocate {
                        let Some(buf_va) = k
                            .allocator
                            .lock()
                            .unwrap()
                            .alloc(needed as u32, POOL_ALLOC_ALIGN)
                        else {
                            return_with_abi(
                                ctx,
                                mem,
                                Abi::Stdcall { stack_bytes: 12 },
                                NTSTATUS_NO_MEMORY,
                            )?;
                            return Ok(());
                        };
                        mem.set_permissions(buf_va, needed, PagePerm::READ | PagePerm::WRITE);
                        if !ansi_bytes.is_empty() {
                            mem.write_bytes(buf_va, &ansi_bytes)?;
                        }
                        mem.write_u8(buf_va + char_count as u32, 0)?;
                        mem.write_u16(dst_va, char_count as u16)?;
                        mem.write_u16(dst_va + 2, needed as u16)?;
                        mem.write_u32(dst_va + 4, buf_va)?;
                        NTSTATUS_SUCCESS
                    } else {
                        let dst_max = mem.read_u16(dst_va + 2)? as usize;
                        let dst_buf = mem.read_u32(dst_va + 4)?;
                        if dst_buf == 0 {
                            NTSTATUS_INVALID_PARAMETER
                        } else if dst_max < char_count {
                            NTSTATUS_BUFFER_TOO_SMALL
                        } else {
                            if !ansi_bytes.is_empty() {
                                mem.write_bytes(dst_buf, &ansi_bytes)?;
                            }
                            if dst_max >= needed {
                                mem.write_u8(dst_buf + char_count as u32, 0)?;
                            }
                            mem.write_u16(dst_va, char_count as u16)?;
                            NTSTATUS_SUCCESS
                        }
                    }
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, status)?;
                Ok(())
            }),
        );
    }

    // RtlFreeUnicodeString (286): stdcall(1) = 4 bytes
    // (PUNICODE_STRING UnicodeString) -> void
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_RTL_FREE_UNICODE_STRING}"),
            Arc::new(move |ctx, mem, _table| {
                let ustr_va = read_stack_arg(ctx, mem, 0)?;
                if ustr_va != 0 {
                    let buf_va = mem.read_u32(ustr_va + 4)?;
                    if buf_va != 0 {
                        k.allocator.lock().unwrap().free(buf_va);
                    }
                    mem.write_u16(ustr_va, 0)?;
                    mem.write_u16(ustr_va + 2, 0)?;
                    mem.write_u32(ustr_va + 4, 0)?;
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }

    // RtlNtStatusToDosError (301): stdcall(1) = 4 bytes
    // (NTSTATUS Status) -> ULONG DOS error code
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_RTL_NT_STATUS_TO_DOS_ERROR}"),
        Arc::new(move |ctx, mem, _table| {
            let status = read_stack_arg(ctx, mem, 0)?;
            let dos_err = match status {
                NTSTATUS_SUCCESS => 0,
                NTSTATUS_INVALID_HANDLE => 6,
                NTSTATUS_INVALID_PARAMETER => 87,
                NTSTATUS_NO_MEMORY => 14,
                NTSTATUS_OBJECT_NAME_NOT_FOUND | NTSTATUS_NO_SUCH_FILE => 2,
                NTSTATUS_OBJECT_NAME_COLLISION => 183,
                NTSTATUS_ACCESS_DENIED => 5,
                NTSTATUS_END_OF_FILE => 38,
                NTSTATUS_BUFFER_TOO_SMALL => 122,
                _ => 317,
            };
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, dos_err)?;
            Ok(())
        }),
    );

    // RtlUnwind (312): stdcall(4) = 16 bytes -> minimal no-op stub
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_RTL_UNWIND}"),
        Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, 0)?;
            Ok(())
        }),
    );

    // DbgPrint (8): cdecl -> returns NTSTATUS_SUCCESS
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_DBG_PRINT}"),
        Arc::new(move |ctx, mem, _table| {
            let _fmt_va = read_stack_arg(ctx, mem, 0)?;
            return_with_abi(ctx, mem, Abi::Cdecl, NTSTATUS_SUCCESS)?;
            Ok(())
        }),
    );

    // ExAllocatePool (14): stdcall(1) = 4 bytes -> guest VA or 0
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_EX_ALLOCATE_POOL}"),
            Arc::new(move |ctx, mem, _table| {
                let size = read_stack_arg(ctx, mem, 0)?;
                let va = alloc_pool_block(&k, mem, size);
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, va)?;
                Ok(())
            }),
        );
    }

    // ExAllocatePoolWithTag (15): stdcall(2) = 8 bytes -> guest VA or 0
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_EX_ALLOCATE_POOL_WITH_TAG}"),
            Arc::new(move |ctx, mem, _table| {
                let size = read_stack_arg(ctx, mem, 0)?;
                let _tag = read_stack_arg(ctx, mem, 1)?;
                let va = alloc_pool_block(&k, mem, size);
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, va)?;
                Ok(())
            }),
        );
    }

    // ExFreePool (17): stdcall(1) = 4 bytes -> void
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_EX_FREE_POOL}"),
            Arc::new(move |ctx, mem, _table| {
                let ptr = read_stack_arg(ctx, mem, 0)?;
                if ptr != 0 {
                    k.allocator.lock().unwrap().free(ptr);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }

    // ExQueryPoolBlockSize (23): stdcall(1) = 4 bytes -> ULONG
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            "xboxkrnl::ordinal_23",
            Arc::new(move |ctx, mem, _table| {
                let ptr = read_stack_arg(ctx, mem, 0)?;
                let sz = if ptr != 0 {
                    k.allocator.lock().unwrap().query_size(ptr).unwrap_or(0)
                } else {
                    0
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, sz)?;
                Ok(())
            }),
        );
    }

    // PhyGetLinkState (252): stdcall(1) = 4 bytes -> 0 (offline / cable unplugged)
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_PHY_GET_LINK_STATE}"),
        Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        }),
    );
}

/// Registers intentional offline stubs returning `0` for every `xonline::*`
/// and `xnet::*` entry present in `manifest`.
pub fn register_offline_network_stubs(table: &mut DispatchTable, manifest: &SymbolManifest) {
    for sym in &manifest.symbols {
        if sym.key.starts_with("xonline::") || sym.key.starts_with("xnet::") {
            table.register_intentional_stub(sym.key.clone(), sym.abi, 0);
        }
    }
}

fn alloc_pool_block(kernel: &XboxKernelState, mem: &b3_runtime::GuestMemory, size: u32) -> u32 {
    let Some(va) = kernel
        .allocator
        .lock()
        .unwrap()
        .alloc(size, POOL_ALLOC_ALIGN)
    else {
        return 0;
    };
    mem.set_permissions(va, size as usize, PagePerm::READ | PagePerm::WRITE);
    va
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::{CpuContext, DefaultMode, GuestMemory, SymbolDef};
    use b3_xiso::VirtualFileSystem;

    #[test]
    fn timers_ansi_strings_tray_state_and_unimplemented_ordinal_trap_work() {
        let mem = GuestMemory::new();
        let vfs = Arc::new(VirtualFileSystem::new());
        let kernel = Arc::new(XboxKernelState::new(vfs));
        let mut table = DispatchTable::new();
        register(&mut table, Arc::clone(&kernel));

        // Seed KeTickCount export slot in guest memory.
        let scratch = 0x0080_0000;
        let tick_va = scratch + 0x0000;
        mem.write_u32(tick_va, 0xDEAD_BEEF).unwrap();
        kernel.ke_tick_count_va.store(tick_va, Ordering::Relaxed);

        let thunk_perf_ctr = table.alloc_synthetic_thunk("xboxkrnl::ordinal_126");
        let thunk_perf_freq = table.alloc_synthetic_thunk("xboxkrnl::ordinal_127");
        let thunk_sys_time = table.alloc_synthetic_thunk("xboxkrnl::ordinal_128");
        let thunk_tray = table.alloc_synthetic_thunk("xboxkrnl::ordinal_49");
        let thunk_halt = table.alloc_synthetic_thunk("xboxkrnl::ordinal_40");
        let thunk_av_get = table.alloc_synthetic_thunk("xboxkrnl::ordinal_1");
        let thunk_av_tv = table.alloc_synthetic_thunk("xboxkrnl::ordinal_2");
        let thunk_av_set = table.alloc_synthetic_thunk("xboxkrnl::ordinal_3");
        let thunk_av_mode = table.alloc_synthetic_thunk("xboxkrnl::ordinal_4");
        let thunk_dbg = table.alloc_synthetic_thunk("xboxkrnl::ordinal_8");
        let thunk_ex_alloc = table.alloc_synthetic_thunk("xboxkrnl::ordinal_14");
        let thunk_ex_alloc_tag = table.alloc_synthetic_thunk("xboxkrnl::ordinal_15");
        let thunk_ex_free = table.alloc_synthetic_thunk("xboxkrnl::ordinal_17");
        let thunk_phy = table.alloc_synthetic_thunk("xboxkrnl::ordinal_252");
        let thunk_a2u = table.alloc_synthetic_thunk("xboxkrnl::ordinal_260");
        let thunk_free_u = table.alloc_synthetic_thunk("xboxkrnl::ordinal_286");
        let thunk_init_ansi = table.alloc_synthetic_thunk("xboxkrnl::ordinal_289");
        let thunk_nt_to_dos = table.alloc_synthetic_thunk("xboxkrnl::ordinal_301");
        let thunk_u2a = table.alloc_synthetic_thunk("xboxkrnl::ordinal_308");
        let thunk_unwind = table.alloc_synthetic_thunk("xboxkrnl::ordinal_312");
        let thunk_unimpl = table.alloc_synthetic_thunk("xboxkrnl::ordinal_999");

        let mut ctx = CpuContext::new(0, 0x0090_0000);

        // KeQueryPerformanceFrequency writes 3_375_000 (u64).
        let freq_va = scratch + 0x0010;
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_perf_freq,
                &[freq_va],
            )
            .unwrap();
        assert_eq!(mem.read_u64(freq_va).unwrap(), XBOX_PERF_FREQ_HZ);

        // KeQueryPerformanceCounter is monotonic and updates KeTickCount.
        let t1_lo = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 0 },
                thunk_perf_ctr,
                &[],
            )
            .unwrap();
        let t1 = (u64::from(ctx.edx) << 32) | u64::from(t1_lo);
        let tick_after = mem.read_u32(tick_va).unwrap();
        assert_ne!(tick_after, 0xDEAD_BEEF);

        let t2_lo = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 0 },
                thunk_perf_ctr,
                &[],
            )
            .unwrap();
        let t2 = (u64::from(ctx.edx) << 32) | u64::from(t2_lo);
        assert!(t2 >= t1);

        // KeQuerySystemTime writes a FILETIME >= Unix epoch offset.
        let ft_va = scratch + 0x0020;
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_sys_time,
                &[ft_va],
            )
            .unwrap();
        assert!(mem.read_u64(ft_va).unwrap() >= FILETIME_UNIX_EPOCH_OFFSET);

        // HalReadSMCTrayState writes 0x60 (closed tray with game disc).
        let tray_va = scratch + 0x0030;
        let change_va = scratch + 0x0034;
        mem.write_u32(change_va, 7).unwrap();
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                thunk_tray,
                &[tray_va, change_va],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(mem.read_u32(tray_va).unwrap(), SMC_TRAY_CLOSED_MEDIA);
        assert_eq!(mem.read_u32(change_va).unwrap(), 0);

        // AV saved address / display mode / TV encoder option.
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_av_set,
                &[0x0300_0000],
            )
            .unwrap();
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 0 },
                    thunk_av_get,
                    &[],
                )
                .unwrap(),
            0x0300_0000
        );
        let tv_res_va = scratch + 0x0040;
        mem.write_u32(tv_res_va, 0xFFFF).unwrap();
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 16 },
                thunk_av_tv,
                &[0, 1, 2, tv_res_va],
            )
            .unwrap();
        assert_eq!(mem.read_u32(tv_res_va).unwrap(), 0);
        let mode_st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 24 },
                thunk_av_mode,
                &[0, 0, 1, 2, 2560, 0x0400_0000],
            )
            .unwrap();
        assert_eq!(mode_st, NTSTATUS_SUCCESS);
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 0 },
                    thunk_av_get,
                    &[],
                )
                .unwrap(),
            0x0400_0000
        );

        // RtlInitAnsiString + ANSI <-> Unicode round-trip + RtlFreeUnicodeString.
        let cstr_va = scratch + 0x0100;
        let ansi_va = scratch + 0x0120;
        let uni_va = scratch + 0x0130;
        let ansi2_va = scratch + 0x0140;
        mem.write_bytes(cstr_va, b"Burnout3\0").unwrap();

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                thunk_init_ansi,
                &[ansi_va, cstr_va],
            )
            .unwrap();
        assert_eq!(mem.read_u16(ansi_va).unwrap(), 8);
        assert_eq!(mem.read_u16(ansi_va + 2).unwrap(), 9);
        assert_eq!(mem.read_u32(ansi_va + 4).unwrap(), cstr_va);

        let a2u_st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                thunk_a2u,
                &[uni_va, ansi_va, 1],
            )
            .unwrap();
        assert_eq!(a2u_st, NTSTATUS_SUCCESS);
        assert_eq!(mem.read_u16(uni_va).unwrap(), 16);
        assert_eq!(mem.read_u16(uni_va + 2).unwrap(), 18);
        let uni_buf = mem.read_u32(uni_va + 4).unwrap();
        assert_ne!(uni_buf, 0);

        let u2a_st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                thunk_u2a,
                &[ansi2_va, uni_va, 1],
            )
            .unwrap();
        assert_eq!(u2a_st, NTSTATUS_SUCCESS);
        let ansi2_buf = mem.read_u32(ansi2_va + 4).unwrap();
        assert_eq!(mem.read_cstring(ansi2_buf, 32).unwrap(), "Burnout3");

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_free_u,
                &[uni_va],
            )
            .unwrap();
        assert_eq!(mem.read_u16(uni_va).unwrap(), 0);
        assert_eq!(mem.read_u32(uni_va + 4).unwrap(), 0);

        // RtlNtStatusToDosError, RtlUnwind, DbgPrint.
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 4 },
                    thunk_nt_to_dos,
                    &[NTSTATUS_OBJECT_NAME_NOT_FOUND],
                )
                .unwrap(),
            2
        );
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 16 },
                thunk_unwind,
                &[0, 0, 0, 0],
            )
            .unwrap();
        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, thunk_dbg, &[cstr_va])
                .unwrap(),
            NTSTATUS_SUCCESS
        );

        // ExAllocatePool, ExAllocatePoolWithTag, ExFreePool.
        let p1 = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_ex_alloc,
                &[64],
            )
            .unwrap();
        assert_ne!(p1, 0);
        mem.write_u32(p1, 0xCAFE_BABE).unwrap();
        let p2 = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                thunk_ex_alloc_tag,
                &[128, 0x5441_4731],
            )
            .unwrap();
        assert_ne!(p2, 0);
        assert_ne!(p1, p2);
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_ex_free,
                &[p1],
            )
            .unwrap();
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_ex_free,
                &[p2],
            )
            .unwrap();

        // PhyGetLinkState returns 0 (offline).
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 4 },
                    thunk_phy,
                    &[1],
                )
                .unwrap(),
            0
        );

        // register_offline_network_stubs binds xonline::* / xnet::* as IntentionalStub returning 0.
        let manifest = SymbolManifest {
            symbols: vec![
                SymbolDef {
                    key: "xonline::XOnlineStartup".into(),
                    va: 0x0050_0000,
                    size: 4,
                    module: "xonline".into(),
                    abi: Abi::Stdcall { stack_bytes: 4 },
                    default_mode: DefaultMode::TrapStub,
                },
                SymbolDef {
                    key: "xnet::XNetStartup".into(),
                    va: 0x0050_0010,
                    size: 4,
                    module: "xnet".into(),
                    abi: Abi::Stdcall { stack_bytes: 4 },
                    default_mode: DefaultMode::TrapStub,
                },
            ],
        };
        register_offline_network_stubs(&mut table, &manifest);
        table.bind_manifest(&manifest);
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 4 },
                    0x0050_0000,
                    &[0],
                )
                .unwrap(),
            0
        );
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 4 },
                    0x0050_0010,
                    &[0],
                )
                .unwrap(),
            0
        );

        // HalReturnToFirmware traps with ExecTrap::Halted { exit_code: 0 }.
        let halt_err = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_halt,
                &[0],
            )
            .unwrap_err();
        assert!(matches!(halt_err, ExecTrap::Halted { exit_code: 0 }));

        // Unimplemented ordinal traps with ExecTrap::UnimplementedShim.
        let unimpl_err = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 0 },
                thunk_unimpl,
                &[],
            )
            .unwrap_err();
        match unimpl_err {
            ExecTrap::UnimplementedShim(report) => {
                assert_eq!(report.symbol_key, "xboxkrnl::ordinal_999");
            }
            other => panic!("expected UnimplementedShim, got {other:?}"),
        }
    }
}
