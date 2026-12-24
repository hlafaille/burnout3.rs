//! RenderWare 3.6 Plugin Toolkit Registry (`RwPluginRegistry` / `RwPluginRegEntry`).

use std::sync::{Arc, Mutex};

use b3_runtime::{
    Abi, CpuContext, DispatchTable, ExecTrap, GuestMemory, MemFault, read_stack_arg,
    return_with_abi,
};

/// Default base virtual address for plugin-extended object allocations in guest RAM.
pub const DEFAULT_PLUGIN_ARENA_BASE: u32 = 0x0410_0000;

/// Default capacity in bytes for plugin-extended object allocations (8 MiB).
pub const DEFAULT_PLUGIN_ARENA_SIZE: u32 = 0x0080_0000;

/// Byte size of a 32-bit guest `RwPluginRegistry` header.
pub const RW_PLUGIN_REGISTRY_HEADER_SIZE: u32 = 24;

/// Byte size of a 32-bit guest `RwPluginRegEntry` node.
pub const RW_PLUGIN_REG_ENTRY_SIZE: u32 = 60;

/// Registered extension plugin entry inside an [`RwPluginRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RwPluginEntry {
    pub plugin_id: u32,
    pub offset: u32,
    pub size: u32,
    pub constructor_cb: u32,
    pub destructor_cb: u32,
    pub copy_cb: u32,
    pub read_cb: u32,
    pub write_cb: u32,
    pub get_size_cb: u32,
    pub always_cb: u32,
    pub rights_cb: u32,
    /// Guest virtual address of the mirrored `RwPluginRegEntry` node (0 if unmirrored).
    pub entry_va: u32,
}

impl RwPluginEntry {
    /// Writes this entry as a 32-bit RenderWare `RwPluginRegEntry` into guest RAM.
    pub fn write_to_guest(
        &self,
        mem: &GuestMemory,
        prev_va: u32,
        next_va: u32,
        parent_registry_va: u32,
    ) -> Result<(), MemFault> {
        if self.entry_va == 0 {
            return Ok(());
        }
        let va = self.entry_va;
        mem.write_u32(va.wrapping_add(0x00), self.offset)?;
        mem.write_u32(va.wrapping_add(0x04), self.size)?;
        mem.write_u32(va.wrapping_add(0x08), self.plugin_id)?;
        mem.write_u32(va.wrapping_add(0x0C), self.read_cb)?;
        mem.write_u32(va.wrapping_add(0x10), self.write_cb)?;
        mem.write_u32(va.wrapping_add(0x14), self.get_size_cb)?;
        mem.write_u32(va.wrapping_add(0x18), self.always_cb)?;
        mem.write_u32(va.wrapping_add(0x1C), self.rights_cb)?;
        mem.write_u32(va.wrapping_add(0x20), self.constructor_cb)?;
        mem.write_u32(va.wrapping_add(0x24), self.destructor_cb)?;
        mem.write_u32(va.wrapping_add(0x28), self.copy_cb)?;
        mem.write_u32(va.wrapping_add(0x2C), 0)?; // errStr
        mem.write_u32(va.wrapping_add(0x30), next_va)?;
        mem.write_u32(va.wrapping_add(0x34), prev_va)?;
        mem.write_u32(va.wrapping_add(0x38), parent_registry_va)?;
        Ok(())
    }
}

/// Manages RenderWare base + plugin tail allocations and guest plugin callbacks.
#[derive(Debug, Clone)]
pub struct RwPluginRegistry {
    /// Optional guest virtual address mirroring the `RwPluginRegistry` header.
    pub registry_va: u32,
    pub base_size: u32,
    pub total_size: u32,
    pub max_size: u32,
    pub entries: Vec<RwPluginEntry>,
    arena_base: u32,
    arena_size: u32,
    arena_cursor: u32,
}

impl RwPluginRegistry {
    /// Creates a plugin registry for a base struct of `base_size` bytes.
    pub fn new(base_size: u32) -> Self {
        Self::with_arena(
            base_size,
            DEFAULT_PLUGIN_ARENA_BASE,
            DEFAULT_PLUGIN_ARENA_SIZE,
        )
    }

    /// Creates a plugin registry allocating objects and mirrored nodes inside `[arena_base, arena_base + arena_size)`.
    pub fn with_arena(base_size: u32, arena_base: u32, arena_size: u32) -> Self {
        let aligned_base = (base_size + 3) & !3;
        Self {
            registry_va: 0,
            base_size: aligned_base,
            total_size: aligned_base,
            max_size: 0x0100_0000,
            entries: Vec::new(),
            arena_base,
            arena_size,
            arena_cursor: 0,
        }
    }

    /// Returns the total byte size of the object including all registered plugin tails.
    #[inline]
    pub fn size_of_struct(&self) -> u32 {
        self.total_size
    }

    /// Allocates an aligned slice from the registry's guest RAM arena.
    fn alloc_arena(&mut self, size: u32, align: u32) -> Option<u32> {
        let mask = align.max(1).next_power_of_two() - 1;
        let aligned = (self.arena_cursor.checked_add(mask)?) & !mask;
        let end = aligned.checked_add(size.max(1))?;
        if end > self.arena_size {
            return None;
        }
        self.arena_cursor = end;
        Some(self.arena_base.wrapping_add(aligned))
    }

    /// Registers a plugin extension and returns its byte offset inside the object.
    pub fn register_plugin(
        &mut self,
        plugin_id: u32,
        size: u32,
        constructor_cb: u32,
        destructor_cb: u32,
        copy_cb: u32,
    ) -> u32 {
        let offset = self.total_size;
        let aligned_size = (size + 3) & !3;
        self.total_size = self.total_size.wrapping_add(aligned_size);
        self.entries.push(RwPluginEntry {
            plugin_id,
            offset,
            size,
            constructor_cb,
            destructor_cb,
            copy_cb,
            ..Default::default()
        });
        offset
    }

    /// Registers a plugin extension and mirrors the registry header and linked list in guest RAM.
    pub fn register_plugin_mirror(
        &mut self,
        mem: &GuestMemory,
        plugin_id: u32,
        size: u32,
        constructor_cb: u32,
        destructor_cb: u32,
        copy_cb: u32,
    ) -> Result<u32, MemFault> {
        if self.registry_va == 0 {
            self.registry_va = self
                .alloc_arena(RW_PLUGIN_REGISTRY_HEADER_SIZE, 16)
                .unwrap_or(0);
        }
        let entry_va = self.alloc_arena(RW_PLUGIN_REG_ENTRY_SIZE, 16).unwrap_or(0);

        let offset = self.total_size;
        let aligned_size = (size + 3) & !3;
        self.total_size = self.total_size.wrapping_add(aligned_size);
        self.entries.push(RwPluginEntry {
            plugin_id,
            offset,
            size,
            constructor_cb,
            destructor_cb,
            copy_cb,
            entry_va,
            ..Default::default()
        });
        self.sync_to_guest(mem)?;
        Ok(offset)
    }

    /// Mirrors `RwPluginRegistry` header (`sizeOfStruct`, `origSizeOfStruct`, etc.) and entries to guest RAM.
    pub fn sync_to_guest(&self, mem: &GuestMemory) -> Result<(), MemFault> {
        if self.registry_va == 0 {
            return Ok(());
        }
        let first = self.entries.first().map(|e| e.entry_va).unwrap_or(0);
        let last = self.entries.last().map(|e| e.entry_va).unwrap_or(0);

        mem.write_u32(self.registry_va.wrapping_add(0x00), self.total_size)?;
        mem.write_u32(self.registry_va.wrapping_add(0x04), self.base_size)?;
        mem.write_u32(self.registry_va.wrapping_add(0x08), self.max_size)?;
        mem.write_u32(self.registry_va.wrapping_add(0x0C), 0)?; // staticAlloc
        mem.write_u32(self.registry_va.wrapping_add(0x10), first)?;
        mem.write_u32(self.registry_va.wrapping_add(0x14), last)?;

        for (i, entry) in self.entries.iter().enumerate() {
            let prev_va = i
                .checked_sub(1)
                .and_then(|idx| self.entries.get(idx))
                .map(|e| e.entry_va)
                .unwrap_or(0);
            let next_va = self.entries.get(i + 1).map(|e| e.entry_va).unwrap_or(0);
            entry.write_to_guest(mem, prev_va, next_va, self.registry_va)?;
        }
        Ok(())
    }

    /// Allocates `base_size + plugin_tail` bytes zero-initialized in guest RAM.
    pub fn alloc_object(&mut self, mem: &GuestMemory) -> Result<u32, MemFault> {
        let total = self.total_size.max(1);
        let Some(va) = self.alloc_arena(total, 16) else {
            return Ok(0);
        };
        let zeros = vec![0u8; total as usize];
        mem.write_bytes(va, &zeros)?;
        Ok(va)
    }

    /// Looks up a registered plugin entry by `plugin_id`.
    pub fn find_entry(&self, plugin_id: u32) -> Option<&RwPluginEntry> {
        self.entries.iter().find(|e| e.plugin_id == plugin_id)
    }

    /// Mutably looks up a registered plugin entry by `plugin_id`.
    pub fn find_entry_mut(&mut self, plugin_id: u32) -> Option<&mut RwPluginEntry> {
        self.entries.iter_mut().find(|e| e.plugin_id == plugin_id)
    }

    /// Invokes every registered plugin `constructor_cb(object_va, offset, size)` via `dispatch.call_guest`.
    pub fn init_object(
        &self,
        ctx: &mut CpuContext,
        mem: &GuestMemory,
        dispatch: &DispatchTable,
        object_va: u32,
    ) -> Result<u32, ExecTrap> {
        init_object_entries(&self.entries, ctx, mem, dispatch, object_va)
    }

    /// Invokes every registered plugin `destructor_cb(object_va, offset, size)` in reverse order via `dispatch.call_guest`.
    pub fn deinit_object(
        &self,
        ctx: &mut CpuContext,
        mem: &GuestMemory,
        dispatch: &DispatchTable,
        object_va: u32,
    ) -> Result<u32, ExecTrap> {
        deinit_object_entries(&self.entries, ctx, mem, dispatch, object_va)
    }

    /// Copies plugin tails from `src_va` to `dst_va`, invoking `copy_cb(dst_va, src_va, offset, size)` when registered.
    pub fn copy_object(
        &self,
        ctx: &mut CpuContext,
        mem: &GuestMemory,
        dispatch: &DispatchTable,
        dst_va: u32,
        src_va: u32,
    ) -> Result<u32, ExecTrap> {
        copy_object_entries(&self.entries, ctx, mem, dispatch, dst_va, src_va)
    }
}

/// Helper invoking constructor callbacks over a cloned slice so mutex locks are never held across reentrant calls.
pub fn init_object_entries(
    entries: &[RwPluginEntry],
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    dispatch: &DispatchTable,
    object_va: u32,
) -> Result<u32, ExecTrap> {
    if object_va == 0 {
        return Ok(0);
    }
    for entry in entries {
        if entry.constructor_cb != 0 {
            dispatch.call_guest(
                ctx,
                mem,
                Abi::Cdecl,
                entry.constructor_cb,
                &[object_va, entry.offset, entry.size],
            )?;
        }
    }
    Ok(object_va)
}

/// Helper invoking destructor callbacks in reverse order over a cloned slice.
pub fn deinit_object_entries(
    entries: &[RwPluginEntry],
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    dispatch: &DispatchTable,
    object_va: u32,
) -> Result<u32, ExecTrap> {
    if object_va == 0 {
        return Ok(0);
    }
    for entry in entries.iter().rev() {
        if entry.destructor_cb != 0 {
            dispatch.call_guest(
                ctx,
                mem,
                Abi::Cdecl,
                entry.destructor_cb,
                &[object_va, entry.offset, entry.size],
            )?;
        }
    }
    Ok(object_va)
}

/// Helper copying plugin tail bytes or invoking copy callbacks over a cloned slice.
pub fn copy_object_entries(
    entries: &[RwPluginEntry],
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    dispatch: &DispatchTable,
    dst_va: u32,
    src_va: u32,
) -> Result<u32, ExecTrap> {
    if dst_va == 0 || src_va == 0 {
        return Ok(0);
    }
    for entry in entries {
        if entry.copy_cb != 0 {
            dispatch.call_guest(
                ctx,
                mem,
                Abi::Cdecl,
                entry.copy_cb,
                &[dst_va, src_va, entry.offset, entry.size],
            )?;
        } else if entry.size > 0 {
            let mut buf = vec![0u8; entry.size as usize];
            mem.read_bytes(src_va.wrapping_add(entry.offset), &mut buf)?;
            mem.write_bytes(dst_va.wrapping_add(entry.offset), &buf)?;
        }
    }
    Ok(dst_va)
}

/// Registers `rw::plcore::RwPluginRegistry*` native shims into `table`.
pub fn register(table: &mut DispatchTable, registry: Arc<Mutex<RwPluginRegistry>>) {
    let reg_plugin = Arc::clone(&registry);
    table.register_native_symbol(
        "rw::plcore::RwPluginRegistryRegisterPlugin",
        Arc::new(move |ctx, mem, _table| {
            let size = read_stack_arg(ctx, mem, 0)?;
            let plugin_id = read_stack_arg(ctx, mem, 1)?;
            let ctor_cb = read_stack_arg(ctx, mem, 2)?;
            let dtor_cb = read_stack_arg(ctx, mem, 3)?;
            let copy_cb = read_stack_arg(ctx, mem, 4)?;
            let offset = reg_plugin
                .lock()
                .expect("RwPluginRegistry mutex poisoned")
                .register_plugin_mirror(mem, plugin_id, size, ctor_cb, dtor_cb, copy_cb)?;
            return_with_abi(ctx, mem, Abi::Cdecl, offset)?;
            Ok(())
        }),
    );

    let init_reg = Arc::clone(&registry);
    table.register_native_symbol(
        "rw::plcore::RwPluginRegistryInitObject",
        Arc::new(move |ctx, mem, dispatch| {
            let object_va = read_stack_arg(ctx, mem, 0)?;
            let entries = init_reg
                .lock()
                .expect("RwPluginRegistry mutex poisoned")
                .entries
                .clone();
            let res = init_object_entries(&entries, ctx, mem, dispatch, object_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, res)?;
            Ok(())
        }),
    );

    let deinit_reg = Arc::clone(&registry);
    table.register_native_symbol(
        "rw::plcore::RwPluginRegistryDeInitObject",
        Arc::new(move |ctx, mem, dispatch| {
            let object_va = read_stack_arg(ctx, mem, 0)?;
            let entries = deinit_reg
                .lock()
                .expect("RwPluginRegistry mutex poisoned")
                .entries
                .clone();
            let res = deinit_object_entries(&entries, ctx, mem, dispatch, object_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, res)?;
            Ok(())
        }),
    );

    let copy_reg = Arc::clone(&registry);
    table.register_native_symbol(
        "rw::plcore::RwPluginRegistryCopyObject",
        Arc::new(move |ctx, mem, dispatch| {
            let dst_va = read_stack_arg(ctx, mem, 0)?;
            let src_va = read_stack_arg(ctx, mem, 1)?;
            let entries = copy_reg
                .lock()
                .expect("RwPluginRegistry mutex poisoned")
                .entries
                .clone();
            let res = copy_object_entries(&entries, ctx, mem, dispatch, dst_va, src_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, res)?;
            Ok(())
        }),
    );

    let size_reg = Arc::clone(&registry);
    table.register_native_symbol(
        "rw::plcore::RwPluginRegistryGetSizeOfStruct",
        Arc::new(move |ctx, mem, _table| {
            let size = size_reg
                .lock()
                .expect("RwPluginRegistry mutex poisoned")
                .size_of_struct();
            return_with_abi(ctx, mem, Abi::Cdecl, size)?;
            Ok(())
        }),
    );
}
