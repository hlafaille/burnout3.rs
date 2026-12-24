//! RenderWare 3.6 `plcore` guest freelist allocator (`bamemory`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

/// Default base virtual address for the synthetic `plcore` freelist heap.
pub const DEFAULT_FREELIST_HEAP_BASE: u32 = 0x0400_0000;

/// Default total capacity (16 MiB) for the synthetic `plcore` freelist heap.
pub const DEFAULT_FREELIST_HEAP_SIZE: u32 = 0x0100_0000;

/// Host-side tracking record for a guest `RwFreeList` instance.
#[derive(Clone, Debug)]
pub struct RwFreeList {
    pub handle_va: u32,
    pub entry_size: u32,
    pub entries_per_block: u32,
    pub alignment: u32,
    pub block_bases: Vec<u32>,
    pub free_slots: Vec<u32>,
}

/// Manages guest `RwFreeList` allocations inside a dedicated guest virtual region.
#[derive(Debug)]
pub struct RwFreeListManager {
    heap_base: u32,
    heap_size: u32,
    cursor: u32,
    lists: HashMap<u32, RwFreeList>,
}

impl Default for RwFreeListManager {
    fn default() -> Self {
        Self::new(DEFAULT_FREELIST_HEAP_BASE, DEFAULT_FREELIST_HEAP_SIZE)
    }
}

impl RwFreeListManager {
    /// Creates a new freelist manager spanning `[heap_base, heap_base + heap_size)`.
    pub fn new(heap_base: u32, heap_size: u32) -> Self {
        Self {
            heap_base,
            heap_size,
            cursor: 0,
            lists: HashMap::new(),
        }
    }

    fn bump_alloc(&mut self, size: u32, align: u32) -> Option<u32> {
        let mask = align.max(4).next_power_of_two() - 1;
        let aligned = self.cursor.checked_add(mask)? & !mask;
        let end = aligned.checked_add(size.max(4))?;
        if end > self.heap_size {
            return None;
        }
        self.cursor = end;
        Some(self.heap_base.wrapping_add(aligned))
    }

    /// Creates a new `RwFreeList` and returns its synthetic guest handle VA.
    pub fn create(&mut self, entry_size: u32, entries_per_block: u32, alignment: u32) -> u32 {
        let entry_size = entry_size.max(4);
        let entries_per_block = entries_per_block.max(1);
        let align = alignment.max(4).next_power_of_two();
        let stride = (entry_size + align - 1) & !(align - 1);

        let Some(handle_va) = self.bump_alloc(32, 16) else {
            return 0;
        };
        let list = RwFreeList {
            handle_va,
            entry_size: stride,
            entries_per_block,
            alignment: align,
            block_bases: Vec::new(),
            free_slots: Vec::new(),
        };
        self.lists.insert(handle_va, list);
        self.grow_block(handle_va);
        handle_va
    }

    fn grow_block(&mut self, handle_va: u32) -> bool {
        let (entry_size, entries_per_block, align) = match self.lists.get(&handle_va) {
            Some(l) => (l.entry_size, l.entries_per_block, l.alignment),
            None => return false,
        };
        let Some(block_size) = entry_size.checked_mul(entries_per_block) else {
            return false;
        };
        let Some(block_base) = self.bump_alloc(block_size, align) else {
            return false;
        };
        if let Some(list) = self.lists.get_mut(&handle_va) {
            list.block_bases.push(block_base);
            // Push in reverse order so allocations pop lowest-to-highest address first.
            for i in (0..entries_per_block).rev() {
                list.free_slots
                    .push(block_base.wrapping_add(i.wrapping_mul(entry_size)));
            }
            true
        } else {
            false
        }
    }

    /// Destroys the freelist identified by `handle_va`. Returns `true` if it existed.
    pub fn destroy(&mut self, handle_va: u32) -> bool {
        self.lists.remove(&handle_va).is_some()
    }

    /// Allocates one slot from `handle_va`, growing by a new block if exhausted.
    pub fn alloc(&mut self, handle_va: u32) -> u32 {
        let needs_grow = match self.lists.get(&handle_va) {
            Some(list) => list.free_slots.is_empty(),
            None => return 0,
        };
        if needs_grow && !self.grow_block(handle_va) {
            return 0;
        }
        self.lists
            .get_mut(&handle_va)
            .and_then(|list| list.free_slots.pop())
            .unwrap_or(0)
    }

    /// Returns a previously allocated slot back to `handle_va`.
    pub fn free(&mut self, handle_va: u32, entry_va: u32) -> bool {
        if entry_va == 0 {
            return false;
        }
        if let Some(list) = self.lists.get_mut(&handle_va) {
            list.free_slots.push(entry_va);
            true
        } else {
            false
        }
    }

    /// Returns the number of currently free slots in `handle_va`.
    pub fn free_count(&self, handle_va: u32) -> Option<usize> {
        self.lists.get(&handle_va).map(|l| l.free_slots.len())
    }
}

/// Registers `rw::plcore::RwFreeList*` symbolic shims into `table`.
pub fn register(table: &mut DispatchTable) {
    let mgr = Arc::new(Mutex::new(RwFreeListManager::default()));

    let create_mgr = Arc::clone(&mgr);
    table.register_native_symbol(
        "rw::plcore::RwFreeListCreate",
        Arc::new(move |ctx, mem, _table| {
            let entry_size = read_stack_arg(ctx, mem, 0)?;
            let entries_per_block = read_stack_arg(ctx, mem, 1)?;
            let alignment = read_stack_arg(ctx, mem, 2)?;
            let handle = create_mgr
                .lock()
                .expect("RwFreeListManager mutex poisoned")
                .create(entry_size, entries_per_block, alignment);
            return_with_abi(ctx, mem, Abi::Cdecl, handle)?;
            Ok(())
        }),
    );

    let destroy_mgr = Arc::clone(&mgr);
    table.register_native_symbol(
        "rw::plcore::RwFreeListDestroy",
        Arc::new(move |ctx, mem, _table| {
            let handle = read_stack_arg(ctx, mem, 0)?;
            let ok = destroy_mgr
                .lock()
                .expect("RwFreeListManager mutex poisoned")
                .destroy(handle);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    let alloc_mgr = Arc::clone(&mgr);
    table.register_native_symbol(
        "rw::plcore::RwFreeListAlloc",
        Arc::new(move |ctx, mem, _table| {
            let handle = read_stack_arg(ctx, mem, 0)?;
            let slot = alloc_mgr
                .lock()
                .expect("RwFreeListManager mutex poisoned")
                .alloc(handle);
            return_with_abi(ctx, mem, Abi::Cdecl, slot)?;
            Ok(())
        }),
    );

    let free_mgr = Arc::clone(&mgr);
    table.register_native_symbol(
        "rw::plcore::RwFreeListFree",
        Arc::new(move |ctx, mem, _table| {
            let handle = read_stack_arg(ctx, mem, 0)?;
            let entry_va = read_stack_arg(ctx, mem, 1)?;
            let ok = free_mgr
                .lock()
                .expect("RwFreeListManager mutex poisoned")
                .free(handle, entry_va);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::{CpuContext, DefaultMode, GuestMemory, SymbolDef, SymbolManifest};

    #[test]
    fn rw_freelist_create_alloc_free_and_destroy_work() {
        let mut mgr = RwFreeListManager::new(0x0400_0000, 0x0010_0000);
        let handle = mgr.create(24, 2, 16);
        assert_ne!(handle, 0);
        assert_eq!(mgr.free_count(handle), Some(2));

        let a = mgr.alloc(handle);
        let b = mgr.alloc(handle);
        assert_ne!(a, 0);
        assert_ne!(b, 0);
        assert_ne!(a, b);
        assert_eq!(a % 16, 0);
        assert_eq!(b % 16, 0);
        assert_eq!(mgr.free_count(handle), Some(0));

        // Exhausting triggers automatic growth of a second block.
        let c = mgr.alloc(handle);
        assert_ne!(c, 0);
        assert_ne!(c, a);
        assert_ne!(c, b);
        assert_eq!(mgr.free_count(handle), Some(1));

        // Freeing reuses the freed slot on the next alloc.
        assert!(mgr.free(handle, a));
        assert_eq!(mgr.alloc(handle), a);
        assert!(mgr.destroy(handle));
        assert_eq!(mgr.alloc(handle), 0);

        // Verify DispatchTable shim wiring.
        let mem = GuestMemory::new();
        let mut table = DispatchTable::new();
        register(&mut table);
        let manifest = SymbolManifest {
            symbols: vec![
                SymbolDef {
                    key: "rw::plcore::RwFreeListCreate".into(),
                    va: 0x0042_0000,
                    size: 0x10,
                    module: "plcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
                SymbolDef {
                    key: "rw::plcore::RwFreeListAlloc".into(),
                    va: 0x0042_0010,
                    size: 0x10,
                    module: "plcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
                SymbolDef {
                    key: "rw::plcore::RwFreeListFree".into(),
                    va: 0x0042_0020,
                    size: 0x10,
                    module: "plcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
                SymbolDef {
                    key: "rw::plcore::RwFreeListDestroy".into(),
                    va: 0x0042_0030,
                    size: 0x10,
                    module: "plcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
            ],
        };
        table.bind_manifest(&manifest);

        let mut ctx = CpuContext::new(0x0010_0000, 0x0030_0000);
        let fl = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, 0x0042_0000, &[32, 4, 16])
            .unwrap();
        assert_ne!(fl, 0);
        let slot = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, 0x0042_0010, &[fl])
            .unwrap();
        assert_ne!(slot, 0);
        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, 0x0042_0020, &[fl, slot])
                .unwrap(),
            1
        );
        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, 0x0042_0010, &[fl])
                .unwrap(),
            slot
        );
        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, 0x0042_0030, &[fl])
                .unwrap(),
            1
        );
    }
}
