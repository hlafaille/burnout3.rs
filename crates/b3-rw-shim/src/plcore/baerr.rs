//! RenderWare 3.6 `plcore` error state get/set shims (`baerr`).

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

/// Guest-RAM layout of RenderWare 3.6 `RwError` (8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RwError {
    pub plugin_id: i32,
    pub error_code: i32,
}

const _: () = assert!(std::mem::size_of::<RwError>() == 8);

/// Reads an `RwError` from guest memory at `va`.
pub fn read_rw_error(mem: &GuestMemory, va: u32) -> Result<RwError, MemFault> {
    Ok(RwError {
        plugin_id: mem.read_u32(va)? as i32,
        error_code: mem.read_u32(va.wrapping_add(0x04))? as i32,
    })
}

/// Writes an `RwError` to guest memory at `va`.
pub fn write_rw_error(mem: &GuestMemory, va: u32, err: RwError) -> Result<(), MemFault> {
    mem.write_u32(va, err.plugin_id as u32)?;
    mem.write_u32(va.wrapping_add(0x04), err.error_code as u32)
}

/// Registers `rw::plcore::RwErrorSet` and `rw::plcore::RwErrorGet` into `table`.
pub fn register(table: &mut DispatchTable) {
    let state = Arc::new(Mutex::new(RwError::default()));

    let set_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::plcore::RwErrorSet",
        Arc::new(move |ctx, mem, _table| {
            let err_va = read_stack_arg(ctx, mem, 0)?;
            if err_va != 0 {
                let err = read_rw_error(mem, err_va)?;
                *set_state.lock().expect("RwError mutex poisoned") = err;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, err_va)?;
            Ok(())
        }),
    );

    let get_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::plcore::RwErrorGet",
        Arc::new(move |ctx, mem, _table| {
            let out_va = read_stack_arg(ctx, mem, 0)?;
            let err = {
                let mut guard = get_state.lock().expect("RwError mutex poisoned");
                let current = *guard;
                *guard = RwError::default();
                current
            };
            if out_va != 0 {
                write_rw_error(mem, out_va, err)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, out_va)?;
            Ok(())
        }),
    );
}
