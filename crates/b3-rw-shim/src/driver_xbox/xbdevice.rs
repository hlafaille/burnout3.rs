//! RenderWare 3.6 Xbox device system callback (`_rwXboxDeviceSystem`).

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

use super::RwDriverState;

/// Number of function pointers in RenderWare 3.6's standard callbacks array.
pub const NUM_STANDARD_FUNCTIONS: usize = 29;

/// Byte offset of `zBufferNear` (`f32 = 0.0`) inside guest `RwDevice`.
pub const RW_DEVICE_ZBUFFER_NEAR_OFFSET: u32 = 0x04;

/// Byte offset of `zBufferFar` (`f32 = 1.0`) inside guest `RwDevice`.
pub const RW_DEVICE_ZBUFFER_FAR_OFFSET: u32 = 0x08;

/// `RwDeviceSystemRequest` values from RenderWare 3.6.
pub const RW_DEVICE_SYSTEM_OPEN: u32 = 0x00;
pub const RW_DEVICE_SYSTEM_CLOSE: u32 = 0x01;
pub const RW_DEVICE_SYSTEM_START: u32 = 0x02;
pub const RW_DEVICE_SYSTEM_STOP: u32 = 0x03;
pub const RW_DEVICE_SYSTEM_REGISTER: u32 = 0x04;
pub const RW_DEVICE_SYSTEM_GETNUMMODES: u32 = 0x05;
pub const RW_DEVICE_SYSTEM_GETMODEINFO: u32 = 0x06;
pub const RW_DEVICE_SYSTEM_USEMODE: u32 = 0x07;
pub const RW_DEVICE_SYSTEM_FOCUS: u32 = 0x08;
pub const RW_DEVICE_SYSTEM_INITIATESTOP: u32 = 0x09;
pub const RW_DEVICE_SYSTEM_STANDARDS: u32 = 0x0A;
pub const RW_DEVICE_SYSTEM_GETTEXMEMSIZE: u32 = 0x0B;
pub const RW_DEVICE_SYSTEM_FINALIZESTART: u32 = 0x0C;

/// Simulated Xbox video memory size reported by `rwDEVICESYSTEMGETTEXMEMSIZE` (32 MiB).
const SIMULATED_TEX_MEM_SIZE: u32 = 32 * 1024 * 1024;

/// Registers `rw::driver_xbox::_rwXboxDeviceSystem` in `table`.
pub fn register_device(table: &mut DispatchTable, state: Arc<Mutex<RwDriverState>>) {
    table.register_native_symbol(
        "rw::driver_xbox::_rwXboxDeviceSystem",
        Arc::new(move |ctx, mem, _table| {
            let request = read_stack_arg(ctx, mem, 0)?;
            let out_ptr = read_stack_arg(ctx, mem, 1)?;
            let _in_out_ptr = read_stack_arg(ctx, mem, 2)?;
            let num_in = read_stack_arg(ctx, mem, 3)? as i32;

            let ok = match request {
                RW_DEVICE_SYSTEM_OPEN => {
                    let mut guard = state.lock().expect("RwDriverState mutex poisoned");
                    guard.is_open = true;
                    true
                }
                RW_DEVICE_SYSTEM_CLOSE => {
                    let mut guard = state.lock().expect("RwDriverState mutex poisoned");
                    guard.is_started = false;
                    guard.is_open = false;
                    true
                }
                RW_DEVICE_SYSTEM_START => {
                    let mut guard = state.lock().expect("RwDriverState mutex poisoned");
                    guard.is_started = true;
                    true
                }
                RW_DEVICE_SYSTEM_STOP => {
                    let mut guard = state.lock().expect("RwDriverState mutex poisoned");
                    guard.is_started = false;
                    true
                }
                RW_DEVICE_SYSTEM_REGISTER => {
                    if out_ptr != 0 {
                        // Guest RwDevice layout:
                        // +0x00: gammaCorrection (f32 = 1.0)
                        // +0x04: zBufferNear     (f32 = 0.0)
                        // +0x08: zBufferFar      (f32 = 1.0)
                        mem.write_f32(out_ptr, 1.0)?;
                        mem.write_f32(out_ptr.wrapping_add(RW_DEVICE_ZBUFFER_NEAR_OFFSET), 0.0)?;
                        mem.write_f32(out_ptr.wrapping_add(RW_DEVICE_ZBUFFER_FAR_OFFSET), 1.0)?;
                        let mut guard = state.lock().expect("RwDriverState mutex poisoned");
                        guard.device_va = out_ptr;
                    }
                    true
                }
                RW_DEVICE_SYSTEM_GETNUMMODES => {
                    if out_ptr != 0 {
                        mem.write_u32(out_ptr, 1)?;
                    }
                    true
                }
                RW_DEVICE_SYSTEM_GETMODEINFO => {
                    if out_ptr != 0 {
                        let guard = state.lock().expect("RwDriverState mutex poisoned");
                        // Guest RwVideoMode layout:
                        // +0x00: width (i32)
                        // +0x04: height (i32)
                        // +0x08: depth (i32)
                        // +0x0C: flags (u32, 1 = rwVIDEOMODEEXCLUSIVE)
                        // +0x10: refRate (i32)
                        // +0x14: format (u32)
                        mem.write_u32(out_ptr, guard.screen_width)?;
                        mem.write_u32(out_ptr.wrapping_add(0x04), guard.screen_height)?;
                        mem.write_u32(out_ptr.wrapping_add(0x08), 32)?;
                        mem.write_u32(out_ptr.wrapping_add(0x0C), 1)?;
                        mem.write_u32(out_ptr.wrapping_add(0x10), 60)?;
                        mem.write_u32(out_ptr.wrapping_add(0x14), 0)?;
                    }
                    true
                }
                RW_DEVICE_SYSTEM_USEMODE => {
                    if num_in == 0 {
                        let mut guard = state.lock().expect("RwDriverState mutex poisoned");
                        guard.current_mode = 0;
                        true
                    } else {
                        false
                    }
                }
                RW_DEVICE_SYSTEM_FOCUS | RW_DEVICE_SYSTEM_INITIATESTOP | RW_DEVICE_SYSTEM_FINALIZESTART => {
                    true
                }
                RW_DEVICE_SYSTEM_STANDARDS => {
                    if out_ptr != 0 {
                        let mut guard = state.lock().expect("RwDriverState mutex poisoned");
                        guard.standards_va = out_ptr;
                        let count = if num_in > 0 {
                            (num_in as usize).min(NUM_STANDARD_FUNCTIONS)
                        } else {
                            NUM_STANDARD_FUNCTIONS
                        };
                        for i in 0..count {
                            let va = out_ptr.wrapping_add((i as u32) * 4);
                            mem.write_u32(va, guard.standard_thunks[i])?;
                        }
                    }
                    true
                }
                RW_DEVICE_SYSTEM_GETTEXMEMSIZE => {
                    if out_ptr != 0 {
                        mem.write_u32(out_ptr, SIMULATED_TEX_MEM_SIZE)?;
                    }
                    true
                }
                _ => false,
            };

            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );
}
