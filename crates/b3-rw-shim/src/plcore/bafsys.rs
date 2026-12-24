//! RenderWare 3.6 file system callback table wrapper (`RwFileFunctions`).

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

/// Byte size of a 32-bit guest `RwFileFunctions` table (11 function pointers).
pub const RW_FILE_FUNCTIONS_SIZE: u32 = 44;

/// Mirror of RenderWare 3.6 `RwFileFunctions` callback pointers stored in guest RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RwFileFunctions {
    pub rwfexist: u32,
    pub rwfopen: u32,
    pub rwfclose: u32,
    pub rwfread: u32,
    pub rwfwrite: u32,
    pub rwfgets: u32,
    pub rwfputs: u32,
    pub rwfeof: u32,
    pub rwfseek: u32,
    pub rwfflush: u32,
    pub rwftell: u32,
}

impl RwFileFunctions {
    /// Reads all 11 callback pointers from guest address `va`.
    pub fn read_from_guest(mem: &GuestMemory, va: u32) -> Result<Self, MemFault> {
        Ok(Self {
            rwfexist: mem.read_u32(va.wrapping_add(0x00))?,
            rwfopen: mem.read_u32(va.wrapping_add(0x04))?,
            rwfclose: mem.read_u32(va.wrapping_add(0x08))?,
            rwfread: mem.read_u32(va.wrapping_add(0x0C))?,
            rwfwrite: mem.read_u32(va.wrapping_add(0x10))?,
            rwfgets: mem.read_u32(va.wrapping_add(0x14))?,
            rwfputs: mem.read_u32(va.wrapping_add(0x18))?,
            rwfeof: mem.read_u32(va.wrapping_add(0x1C))?,
            rwfseek: mem.read_u32(va.wrapping_add(0x20))?,
            rwfflush: mem.read_u32(va.wrapping_add(0x24))?,
            rwftell: mem.read_u32(va.wrapping_add(0x28))?,
        })
    }

    /// Writes all 11 callback pointers into guest address `va`.
    pub fn write_to_guest(&self, mem: &GuestMemory, va: u32) -> Result<(), MemFault> {
        mem.write_u32(va.wrapping_add(0x00), self.rwfexist)?;
        mem.write_u32(va.wrapping_add(0x04), self.rwfopen)?;
        mem.write_u32(va.wrapping_add(0x08), self.rwfclose)?;
        mem.write_u32(va.wrapping_add(0x0C), self.rwfread)?;
        mem.write_u32(va.wrapping_add(0x10), self.rwfwrite)?;
        mem.write_u32(va.wrapping_add(0x14), self.rwfgets)?;
        mem.write_u32(va.wrapping_add(0x18), self.rwfputs)?;
        mem.write_u32(va.wrapping_add(0x1C), self.rwfeof)?;
        mem.write_u32(va.wrapping_add(0x20), self.rwfseek)?;
        mem.write_u32(va.wrapping_add(0x24), self.rwfflush)?;
        mem.write_u32(va.wrapping_add(0x28), self.rwftell)?;
        Ok(())
    }
}

/// Shared state tracking the active `RwFileFunctions` table and its guest VA.
#[derive(Debug, Clone, Default)]
pub struct RwFileSystemState {
    pub functions: RwFileFunctions,
    pub table_va: u32,
}

impl RwFileSystemState {
    /// Creates an empty file system table wrapper.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a wrapper anchored at guest virtual address `table_va`.
    pub fn with_table_va(table_va: u32) -> Self {
        Self {
            functions: RwFileFunctions::default(),
            table_va,
        }
    }
}

/// Registers `rw::plcore::RwOsGetFileInterface` and `rw::plcore::RwOsSetFileInterface`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<RwFileSystemState>>) {
    let get_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::plcore::RwOsGetFileInterface",
        Arc::new(move |ctx, mem, _table| {
            let va = get_state
                .lock()
                .expect("RwFileSystemState mutex poisoned")
                .table_va;
            return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            Ok(())
        }),
    );

    let set_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::plcore::RwOsSetFileInterface",
        Arc::new(move |ctx, mem, _table| {
            let src_va = read_stack_arg(ctx, mem, 0)?;
            if src_va != 0 {
                let funcs = RwFileFunctions::read_from_guest(mem, src_va)?;
                let mut guard = set_state.lock().expect("RwFileSystemState mutex poisoned");
                guard.functions = funcs;
                if guard.table_va != 0 {
                    funcs.write_to_guest(mem, guard.table_va)?;
                } else {
                    guard.table_va = src_va;
                }
            }
            return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );
}
