//! Xbox OS interface timer and debug message helper shims.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

static TIMER_EPOCH: OnceLock<Instant> = OnceLock::new();

/// Returns monotonic elapsed milliseconds since first call.
pub fn timer_now_ms() -> u32 {
    let epoch = TIMER_EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_millis() as u32
}

/// Registers Xbox OS interface helper shims in `table`.
pub fn register_osintf(table: &mut DispatchTable) {
    table.register_intentional_stub("rw::driver_xbox::_rwXboxOsIntfInit", Abi::Cdecl, 1);
    table.register_intentional_stub("rw::driver_xbox::_rwXboxOsIntfClose", Abi::Cdecl, 1);

    table.register_native_symbol(
        "rw::driver_xbox::RwOsGetTimer",
        Arc::new(|ctx, mem, _table| {
            let ms = timer_now_ms();
            return_with_abi(ctx, mem, Abi::Cdecl, ms)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::driver_xbox::RwOsDebugMessage",
        Arc::new(|ctx, mem, _table| {
            let msg_ptr = read_stack_arg(ctx, mem, 0)?;
            if msg_ptr != 0 {
                let _ = mem.read_cstring(msg_ptr, 256);
            }
            return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );
}
