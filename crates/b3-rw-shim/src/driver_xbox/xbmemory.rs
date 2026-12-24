//! RenderWare 3.6 Xbox memory allocation adapter helpers.

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

/// Default base virtual address for the synthetic RenderWare shim heap.
pub const DEFAULT_RW_HEAP_BASE: u32 = 0x0200_0000;

/// Default capacity in bytes for the synthetic RenderWare shim heap (16 MiB).
pub const DEFAULT_RW_HEAP_SIZE: u32 = 0x0100_0000;

/// Simple aligned bump allocator backing RenderWare memory adapter calls in guest RAM.
#[derive(Clone, Debug)]
pub struct RwMemAdapter {
    base: u32,
    size: u32,
    cursor: u32,
}

impl Default for RwMemAdapter {
    fn default() -> Self {
        Self::new(DEFAULT_RW_HEAP_BASE, DEFAULT_RW_HEAP_SIZE)
    }
}

impl RwMemAdapter {
    /// Creates a new bump allocator spanning `[base, base + size)`.
    pub fn new(base: u32, size: u32) -> Self {
        Self {
            base,
            size,
            cursor: 0,
        }
    }

    /// Allocates `size` bytes aligned to `align` (power of two). Returns `None` if exhausted.
    pub fn alloc(&mut self, size: u32, align: u32) -> Option<u32> {
        let align_mask = align.max(1).next_power_of_two() - 1;
        let aligned = (self.cursor.checked_add(align_mask)?) & !align_mask;
        let end = aligned.checked_add(size.max(1))?;
        if end > self.size {
            return None;
        }
        self.cursor = end;
        Some(self.base.wrapping_add(aligned))
    }

    /// No-op free for the bump adapter.
    pub fn free(&mut self, _ptr: u32) {}

    /// Resets the allocation cursor to the beginning of the heap region.
    pub fn reset(&mut self) {
        self.cursor = 0;
    }
}

/// Registers RenderWare Xbox memory allocation adapter shims in `table`.
pub fn register_memory(table: &mut DispatchTable) {
    let heap = Arc::new(Mutex::new(RwMemAdapter::default()));

    let malloc_heap = Arc::clone(&heap);
    table.register_native_symbol(
        "rw::driver_xbox::_rwXboxMalloc",
        Arc::new(move |ctx, mem, _table| {
            let size = read_stack_arg(ctx, mem, 0)?;
            let ptr = malloc_heap
                .lock()
                .expect("RwMemAdapter mutex poisoned")
                .alloc(size, 16)
                .unwrap_or(0);
            return_with_abi(ctx, mem, Abi::Cdecl, ptr)?;
            Ok(())
        }),
    );

    let free_heap = Arc::clone(&heap);
    table.register_native_symbol(
        "rw::driver_xbox::_rwXboxFree",
        Arc::new(move |ctx, mem, _table| {
            let ptr = read_stack_arg(ctx, mem, 0)?;
            free_heap
                .lock()
                .expect("RwMemAdapter mutex poisoned")
                .free(ptr);
            return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
            Ok(())
        }),
    );

    let realloc_heap = Arc::clone(&heap);
    table.register_native_symbol(
        "rw::driver_xbox::_rwXboxRealloc",
        Arc::new(move |ctx, mem, _table| {
            let _old_ptr = read_stack_arg(ctx, mem, 0)?;
            let new_size = read_stack_arg(ctx, mem, 1)?;
            let ptr = realloc_heap
                .lock()
                .expect("RwMemAdapter mutex poisoned")
                .alloc(new_size, 16)
                .unwrap_or(0);
            return_with_abi(ctx, mem, Abi::Cdecl, ptr)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::driver_xbox::_rwXboxCalloc",
        Arc::new(move |ctx, mem, _table| {
            let count = read_stack_arg(ctx, mem, 0)?;
            let elem_size = read_stack_arg(ctx, mem, 1)?;
            let total = count.saturating_mul(elem_size);
            let ptr = heap
                .lock()
                .expect("RwMemAdapter mutex poisoned")
                .alloc(total, 16)
                .unwrap_or(0);
            if ptr != 0 && total > 0 {
                let zeros = vec![0u8; total as usize];
                mem.write_bytes(ptr, &zeros)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, ptr)?;
            Ok(())
        }),
    );
}
