//! `b3-xbox-xmv` — Xbox Movie Player (XMV cutscene) decoder surface.
//!
//! Stage-1 provides clean skip-stubs that hand back a valid dummy decoder handle,
//! report a `640x480` video descriptor, and signal [`XMV_RESULT_END_OF_FILE`] after
//! one frame so game boot advances smoothly past `.xmv` movies.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, GuestMemory, NativeShimFn, read_stack_arg, return_with_abi};

pub mod decoder;

/// `XMVRESULT` indicating a frame was produced cleanly.
pub const XMV_RESULT_OK: u32 = 0;

/// `XMVRESULT` indicating playback reached the end of the movie stream.
pub const XMV_RESULT_END_OF_FILE: u32 = 2;

/// Default width reported by Stage-1 dummy `XMVDecoder_GetVideoDescriptor`.
pub const XMV_DEFAULT_WIDTH: u32 = 640;

/// Default height reported by Stage-1 dummy `XMVDecoder_GetVideoDescriptor`.
pub const XMV_DEFAULT_HEIGHT: u32 = 480;

/// Default frame rate reported by Stage-1 dummy `XMVDecoder_GetVideoDescriptor`.
pub const XMV_DEFAULT_FPS: u32 = 30;

/// Base guest VA for dummy `XMVDecoder` structs allocated by Stage-1 stubs.
const XMV_DUMMY_DECODER_BASE: u32 = 0x6F00_0000;

/// Byte stride between consecutive dummy `XMVDecoder` structs in guest memory.
const XMV_DUMMY_DECODER_STRIDE: u32 = 0x100;

/// Maximum number of concurrent dummy decoder slots before wrapping.
const XMV_MAX_DECODER_SLOTS: u32 = 64;

#[derive(Default)]
struct XmvStage1State {
    next_slot: u32,
    frames_emitted: HashMap<u32, u32>,
}

impl XmvStage1State {
    fn create_decoder(&mut self, mem: &GuestMemory) -> Result<u32, b3_runtime::MemFault> {
        let slot = self.next_slot % XMV_MAX_DECODER_SLOTS;
        self.next_slot = self.next_slot.wrapping_add(1);
        let handle = XMV_DUMMY_DECODER_BASE.wrapping_add(slot * XMV_DUMMY_DECODER_STRIDE);

        // Initialize a clean dummy decoder struct header in guest memory.
        let mut header = [0u8; 16];
        header[0..4].copy_from_slice(&0x584D_5631u32.to_le_bytes()); // "1VMX" tag
        header[4..8].copy_from_slice(&XMV_DEFAULT_WIDTH.to_le_bytes());
        header[8..12].copy_from_slice(&XMV_DEFAULT_HEIGHT.to_le_bytes());
        header[12..16].copy_from_slice(&XMV_DEFAULT_FPS.to_le_bytes());
        mem.write_bytes(handle, &header)?;

        self.frames_emitted.insert(handle, 0);
        Ok(handle)
    }

    fn next_frame(&mut self, handle: u32) -> u32 {
        let count = self.frames_emitted.entry(handle).or_insert(0);
        if *count == 0 {
            *count = 1;
            XMV_RESULT_OK
        } else {
            *count = count.saturating_add(1);
            XMV_RESULT_END_OF_FILE
        }
    }

    fn terminate(&mut self, handle: u32) {
        self.frames_emitted.insert(handle, 1);
    }

    fn close(&mut self, handle: u32) {
        self.frames_emitted.remove(&handle);
    }
}

/// Registers all 6 Stage-1 `XMV` skip-stubs into `table`.
pub fn register_stage1_stubs(table: &mut DispatchTable) {
    let state = Arc::new(Mutex::new(XmvStage1State::default()));

    // 1. HRESULT XMVDecoder_CreateDecoderForFile(DWORD Flags, LPCSTR pszFileName, XMVDecoder **ppDecoder)
    {
        let state = Arc::clone(&state);
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let pp_decoder = read_stack_arg(ctx, mem, 2)?;
            if pp_decoder != 0 {
                let handle = state
                    .lock()
                    .map_err(|_| {
                        b3_runtime::ExecTrap::UnmappedIndirectCall {
                            target_va: 0,
                            caller_va: ctx.eip,
                        }
                    })?
                    .create_decoder(mem)?;
                mem.write_u32(pp_decoder, handle)?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, XMV_RESULT_OK)?;
            Ok(())
        });
        table.register_native_symbol("xmv::XMVDecoder_CreateDecoderForFile", shim);
    }

    // 2. HRESULT XMVDecoder_CreateDecoderForPackets(DWORD Flags, LPVOID pPackets, XMVDecoder **ppDecoder)
    {
        let state = Arc::clone(&state);
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let pp_decoder = read_stack_arg(ctx, mem, 2)?;
            if pp_decoder != 0 {
                let handle = state
                    .lock()
                    .map_err(|_| {
                        b3_runtime::ExecTrap::UnmappedIndirectCall {
                            target_va: 0,
                            caller_va: ctx.eip,
                        }
                    })?
                    .create_decoder(mem)?;
                mem.write_u32(pp_decoder, handle)?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, XMV_RESULT_OK)?;
            Ok(())
        });
        table.register_native_symbol("xmv::XMVDecoder_CreateDecoderForPackets", shim);
    }

    // 3. void XMVDecoder_GetVideoDescriptor(XMVDecoder *pDecoder, XMVVIDEO_DESC *pVideoDescriptor)
    {
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let desc_ptr = read_stack_arg(ctx, mem, 1)?;
            if desc_ptr != 0 {
                // Retail XDK 5849 XMVVIDEO_DESC is 16 bytes (4 DWORDs):
                // Width, Height, FramesPerSecond, AudioStreamCount.
                let mut desc = [0u8; 16];
                desc[0..4].copy_from_slice(&XMV_DEFAULT_WIDTH.to_le_bytes());
                desc[4..8].copy_from_slice(&XMV_DEFAULT_HEIGHT.to_le_bytes());
                desc[8..12].copy_from_slice(&XMV_DEFAULT_FPS.to_le_bytes());
                // AudioStreamCount = 0.
                mem.write_bytes(desc_ptr, &desc)?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 0)?;
            Ok(())
        });
        table.register_native_symbol("xmv::XMVDecoder_GetVideoDescriptor", shim);
    }

    // 4. HRESULT XMVDecoder_GetNextFrame(XMVDecoder *pDecoder, D3DSurface *pSurface, XMVRESULT *pResult)
    {
        let state = Arc::clone(&state);
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let handle = read_stack_arg(ctx, mem, 0)?;
            let result_ptr = read_stack_arg(ctx, mem, 2)?;
            let xmv_result = state
                .lock()
                .map(|mut g| g.next_frame(handle))
                .unwrap_or(XMV_RESULT_END_OF_FILE);
            if result_ptr != 0 {
                mem.write_u32(result_ptr, xmv_result)?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, xmv_result)?;
            Ok(())
        });
        table.register_native_symbol("xmv::XMVDecoder_GetNextFrame", shim);
    }

    // 5. void XMVDecoder_CloseDecoder(XMVDecoder *pDecoder)
    {
        let state = Arc::clone(&state);
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let handle = read_stack_arg(ctx, mem, 0)?;
            if let Ok(mut guard) = state.lock() {
                guard.close(handle);
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        });
        table.register_native_symbol("xmv::XMVDecoder_CloseDecoder", shim);
    }

    // 6. void XMVDecoder_TerminatePlayback(XMVDecoder *pDecoder)
    {
        let state = Arc::clone(&state);
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let handle = read_stack_arg(ctx, mem, 0)?;
            if let Ok(mut guard) = state.lock() {
                guard.terminate(handle);
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
            Ok(())
        });
        table.register_native_symbol("xmv::XMVDecoder_TerminatePlayback", shim);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::CpuContext;

    #[test]
    fn xmv_decoder_reports_640x480_and_signals_eof_after_one_frame() {
        let mem = GuestMemory::new();
        let mut table = DispatchTable::new();
        register_stage1_stubs(&mut table);

        let create_file = table.alloc_synthetic_thunk("xmv::XMVDecoder_CreateDecoderForFile");
        let create_packets = table.alloc_synthetic_thunk("xmv::XMVDecoder_CreateDecoderForPackets");
        let get_desc = table.alloc_synthetic_thunk("xmv::XMVDecoder_GetVideoDescriptor");
        let get_frame = table.alloc_synthetic_thunk("xmv::XMVDecoder_GetNextFrame");
        let terminate = table.alloc_synthetic_thunk("xmv::XMVDecoder_TerminatePlayback");
        let close = table.alloc_synthetic_thunk("xmv::XMVDecoder_CloseDecoder");

        let mut ctx = CpuContext::new(0x0010_0000, 0x0030_0000);
        let pp_decoder = 0x0020_0000;
        let desc_va = 0x0020_0010;
        let result_va = 0x0020_0040;

        let hr = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                create_file,
                &[0, 0, pp_decoder],
            )
            .unwrap();
        assert_eq!(hr, XMV_RESULT_OK);

        let decoder = mem.read_u32(pp_decoder).unwrap();
        assert_ne!(decoder, 0);

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                get_desc,
                &[decoder, desc_va],
            )
            .unwrap();
        assert_eq!(mem.read_u32(desc_va).unwrap(), 640);
        assert_eq!(mem.read_u32(desc_va + 4).unwrap(), 480);
        assert_eq!(mem.read_u32(desc_va + 8).unwrap(), 30);

        // First frame returns OK.
        let r1 = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                get_frame,
                &[decoder, 0, result_va],
            )
            .unwrap();
        assert_eq!(r1, XMV_RESULT_OK);
        assert_eq!(mem.read_u32(result_va).unwrap(), XMV_RESULT_OK);

        // Second frame cleanly signals END_OF_FILE (2).
        let r2 = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                get_frame,
                &[decoder, 0, result_va],
            )
            .unwrap();
        assert_eq!(r2, XMV_RESULT_END_OF_FILE);
        assert_eq!(mem.read_u32(result_va).unwrap(), XMV_RESULT_END_OF_FILE);

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                close,
                &[decoder],
            )
            .unwrap();

        // TerminatePlayback forces immediate EOF on a fresh packet decoder.
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                create_packets,
                &[0, 0, pp_decoder],
            )
            .unwrap();
        let pkt_decoder = mem.read_u32(pp_decoder).unwrap();
        assert_ne!(pkt_decoder, 0);

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                terminate,
                &[pkt_decoder],
            )
            .unwrap();
        let r_term = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                get_frame,
                &[pkt_decoder, 0, result_va],
            )
            .unwrap();
        assert_eq!(r_term, XMV_RESULT_END_OF_FILE);
        assert_eq!(mem.read_u32(result_va).unwrap(), XMV_RESULT_END_OF_FILE);
    }
}
