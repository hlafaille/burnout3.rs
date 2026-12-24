//! RenderWare 3.6 `RwStream` abstraction (`rwSTREAMMEMORY`, `rwSTREAMFILENAME`, `rwSTREAMCUSTOM`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_runtime::{
    Abi, CpuContext, DispatchTable, ExecTrap, GuestMemory, MemFault, read_stack_arg,
    return_with_abi,
};

/// Default base virtual address for synthetic `RwStream` structs allocated in guest RAM.
pub const DEFAULT_STREAM_ARENA_BASE: u32 = 0x0400_0000;

/// Default capacity in bytes for the synthetic `RwStream` arena (1 MiB).
pub const DEFAULT_STREAM_ARENA_SIZE: u32 = 0x0010_0000;

/// Size in bytes of a 32-bit RenderWare 3.6 `RwStream` struct in guest RAM.
pub const RW_STREAM_STRUCT_SIZE: u32 = 32;

/// Field offsets within a 32-bit guest `RwStream`.
pub const RW_STREAM_OFF_TYPE: u32 = 0x00;
pub const RW_STREAM_OFF_ACCESS_TYPE: u32 = 0x04;
pub const RW_STREAM_OFF_POSITION: u32 = 0x08;

/// Field offsets within a 32-bit guest `RwMemory` descriptor.
pub const RW_MEMORY_OFF_START: u32 = 0x00;
pub const RW_MEMORY_OFF_LENGTH: u32 = 0x04;

/// Field offsets within a 32-bit guest `RwStreamCustom` callback table.
pub const RW_STREAM_CUSTOM_OFF_SFNCLOSE: u32 = 0x00;
pub const RW_STREAM_CUSTOM_OFF_SFNREAD: u32 = 0x04;
pub const RW_STREAM_CUSTOM_OFF_SFNWRITE: u32 = 0x08;
pub const RW_STREAM_CUSTOM_OFF_SFNSKIP: u32 = 0x0C;
pub const RW_STREAM_CUSTOM_OFF_DATA: u32 = 0x10;

/// RenderWare 3.6 stream backing type (`RwStreamType`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RwStreamType {
    /// Null/invalid stream type (`rwNASTREAM`).
    #[default]
    NaStream = 0,
    /// Open file handle stream (`rwSTREAMFILE`).
    File = 1,
    /// Path-backed file stream (`rwSTREAMFILENAME`).
    FileName = 2,
    /// Guest memory buffer stream (`rwSTREAMMEMORY`).
    Memory = 3,
    /// Guest callback stream (`rwSTREAMCUSTOM`).
    Custom = 4,
}

impl RwStreamType {
    /// Decodes a raw 32-bit guest `RwStreamType` enum value.
    pub fn from_u32(val: u32) -> Self {
        match val {
            1 => Self::File,
            2 => Self::FileName,
            3 => Self::Memory,
            4 => Self::Custom,
            _ => Self::NaStream,
        }
    }
}

/// RenderWare 3.6 stream access mode (`RwStreamAccessType`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RwStreamAccessType {
    /// Read-only access (`rwSTREAMREAD`).
    #[default]
    Read = 1,
    /// Write access (`rwSTREAMWRITE`).
    Write = 2,
    /// Append access (`rwSTREAMAPPEND`).
    Append = 3,
}

impl RwStreamAccessType {
    /// Decodes a raw 32-bit guest `RwStreamAccessType` enum value.
    pub fn from_u32(val: u32) -> Self {
        match val {
            2 => Self::Write,
            3 => Self::Append,
            _ => Self::Read,
        }
    }
}

/// Guest callback pointers copied from a 32-bit `RwStreamCustom` struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RwStreamCustomCallbacks {
    pub sfnclose: u32,
    pub sfnread: u32,
    pub sfnwrite: u32,
    pub sfnskip: u32,
    pub data: u32,
}

impl RwStreamCustomCallbacks {
    /// Reads an `RwStreamCustom` callback table from guest virtual address `va`.
    pub fn read_from_guest(mem: &GuestMemory, va: u32) -> Result<Self, MemFault> {
        Ok(Self {
            sfnclose: mem.read_u32(va.wrapping_add(RW_STREAM_CUSTOM_OFF_SFNCLOSE))?,
            sfnread: mem.read_u32(va.wrapping_add(RW_STREAM_CUSTOM_OFF_SFNREAD))?,
            sfnwrite: mem.read_u32(va.wrapping_add(RW_STREAM_CUSTOM_OFF_SFNWRITE))?,
            sfnskip: mem.read_u32(va.wrapping_add(RW_STREAM_CUSTOM_OFF_SFNSKIP))?,
            data: mem.read_u32(va.wrapping_add(RW_STREAM_CUSTOM_OFF_DATA))?,
        })
    }
}

/// Backing storage for an active `RwStream`.
#[derive(Debug, Clone)]
pub enum RwStreamBackend {
    /// Null stream (`rwNASTREAM`).
    NaStream,
    /// Guest memory buffer (`rwSTREAMMEMORY`).
    Memory {
        base_va: u32,
        length: u32,
        cursor: u32,
    },
    /// File-backed byte buffer (`rwSTREAMFILENAME` / `rwSTREAMFILE`).
    File {
        data: Vec<u8>,
        cursor: usize,
        path: String,
    },
    /// Reentrant guest callback stream (`rwSTREAMCUSTOM`).
    Custom(RwStreamCustomCallbacks),
}

/// Active stream record tracked by guest `RwStream` virtual address.
#[derive(Debug, Clone)]
pub struct RwStreamEntry {
    pub stream_va: u32,
    pub stream_type: RwStreamType,
    pub access_type: RwStreamAccessType,
    pub position: u32,
    pub backend: RwStreamBackend,
}

/// Table of open RenderWare streams keyed by guest virtual address.
#[derive(Debug, Clone)]
pub struct RwStreamState {
    streams: HashMap<u32, RwStreamEntry>,
    arena_base: u32,
    arena_size: u32,
    arena_cursor: u32,
}

impl Default for RwStreamState {
    fn default() -> Self {
        Self::new()
    }
}

impl RwStreamState {
    /// Creates an empty stream table using the default guest arena.
    pub fn new() -> Self {
        Self::with_arena(DEFAULT_STREAM_ARENA_BASE, DEFAULT_STREAM_ARENA_SIZE)
    }

    /// Creates an empty stream table allocating `RwStream` structs inside `[base, base + size)`.
    pub fn with_arena(arena_base: u32, arena_size: u32) -> Self {
        Self {
            streams: HashMap::new(),
            arena_base,
            arena_size,
            arena_cursor: 0,
        }
    }

    /// Allocates an aligned block in the stream guest arena.
    pub fn alloc_stream_va(&mut self, size: u32) -> Option<u32> {
        let align_mask = 15u32;
        let aligned = (self.arena_cursor.checked_add(align_mask)?) & !align_mask;
        let end = aligned.checked_add(size.max(1))?;
        if end > self.arena_size {
            return None;
        }
        self.arena_cursor = end;
        Some(self.arena_base.wrapping_add(aligned))
    }

    /// Inserts or replaces an open stream record.
    pub fn insert(&mut self, entry: RwStreamEntry) {
        self.streams.insert(entry.stream_va, entry);
    }

    /// Looks up an open stream record by guest VA.
    pub fn get(&self, stream_va: u32) -> Option<&RwStreamEntry> {
        self.streams.get(&stream_va)
    }

    /// Mutably looks up an open stream record by guest VA.
    pub fn get_mut(&mut self, stream_va: u32) -> Option<&mut RwStreamEntry> {
        self.streams.get_mut(&stream_va)
    }

    /// Removes and returns an open stream record by guest VA.
    pub fn remove(&mut self, stream_va: u32) -> Option<RwStreamEntry> {
        self.streams.remove(&stream_va)
    }

    /// Returns the number of currently open streams.
    pub fn len(&self) -> usize {
        self.streams.len()
    }

    /// Returns `true` if no streams are currently open.
    pub fn is_empty(&self) -> bool {
        self.streams.is_empty()
    }
}

/// Reads a NUL-terminated ASCII/UTF-8 string from guest RAM (bounded by `max_len`).
pub fn read_c_string(mem: &GuestMemory, va: u32, max_len: usize) -> Result<String, MemFault> {
    if va == 0 {
        return Ok(String::new());
    }
    let mut bytes = Vec::new();
    for i in 0..max_len {
        let b = mem.read_u8(va.wrapping_add(i as u32))?;
        if b == 0 {
            break;
        }
        bytes.push(b);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Opens a RenderWare stream (`RwStreamOpen`) and allocates its 32-bit `RwStream` header in guest RAM.
pub fn rw_stream_open(
    state: &mut RwStreamState,
    mem: &GuestMemory,
    stream_type: RwStreamType,
    access_type: RwStreamAccessType,
    data_va: u32,
) -> Result<u32, ExecTrap> {
    let backend = match stream_type {
        RwStreamType::NaStream => RwStreamBackend::NaStream,
        RwStreamType::Memory => {
            if data_va == 0 {
                return Ok(0);
            }
            let base_va = mem.read_u32(data_va.wrapping_add(RW_MEMORY_OFF_START))?;
            let length = mem.read_u32(data_va.wrapping_add(RW_MEMORY_OFF_LENGTH))?;
            RwStreamBackend::Memory {
                base_va,
                length,
                cursor: 0,
            }
        }
        RwStreamType::Custom => {
            if data_va == 0 {
                return Ok(0);
            }
            let cbs = RwStreamCustomCallbacks::read_from_guest(mem, data_va)?;
            RwStreamBackend::Custom(cbs)
        }
        RwStreamType::FileName => {
            let path = read_c_string(mem, data_va, 512)?;
            let data = match access_type {
                RwStreamAccessType::Read => match std::fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(_) => return Ok(0),
                },
                RwStreamAccessType::Append => std::fs::read(&path).unwrap_or_default(),
                RwStreamAccessType::Write => Vec::new(),
            };
            let cursor = if access_type == RwStreamAccessType::Append {
                data.len()
            } else {
                0
            };
            RwStreamBackend::File { data, cursor, path }
        }
        RwStreamType::File => RwStreamBackend::File {
            data: Vec::new(),
            cursor: 0,
            path: String::new(),
        },
    };

    let Some(stream_va) = state.alloc_stream_va(RW_STREAM_STRUCT_SIZE) else {
        return Ok(0);
    };

    let initial_pos = match &backend {
        RwStreamBackend::File { cursor, .. } => *cursor as u32,
        _ => 0,
    };

    mem.write_u32(
        stream_va.wrapping_add(RW_STREAM_OFF_TYPE),
        stream_type as u32,
    )?;
    mem.write_u32(
        stream_va.wrapping_add(RW_STREAM_OFF_ACCESS_TYPE),
        access_type as u32,
    )?;
    mem.write_u32(stream_va.wrapping_add(RW_STREAM_OFF_POSITION), initial_pos)?;

    state.insert(RwStreamEntry {
        stream_va,
        stream_type,
        access_type,
        position: initial_pos,
        backend,
    });

    Ok(stream_va)
}

/// Closes a RenderWare stream (`RwStreamClose`) without holding a mutex across guest callbacks.
pub fn rw_stream_close(
    state: &Arc<Mutex<RwStreamState>>,
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    dispatch: &DispatchTable,
    stream_va: u32,
    _data_va: u32,
) -> Result<u32, ExecTrap> {
    let removed = {
        let mut guard = state.lock().expect("RwStreamState mutex poisoned");
        guard.remove(stream_va)
    };
    let Some(entry) = removed else {
        return Ok(0);
    };

    match entry.backend {
        RwStreamBackend::Custom(cbs) => {
            if cbs.sfnclose != 0 {
                let res = dispatch.call_guest(ctx, mem, Abi::Cdecl, cbs.sfnclose, &[cbs.data])?;
                return Ok(if res == 0 { 0 } else { 1 });
            }
            Ok(1)
        }
        RwStreamBackend::File { data, path, .. } => {
            if !path.is_empty()
                && matches!(
                    entry.access_type,
                    RwStreamAccessType::Write | RwStreamAccessType::Append
                )
            {
                let _ = std::fs::write(&path, &data);
            }
            Ok(1)
        }
        RwStreamBackend::Memory { .. } | RwStreamBackend::NaStream => Ok(1),
    }
}

/// Reads up to `length` bytes from `stream_va` into guest address `buf_va` (`RwStreamRead`).
///
/// For `rwSTREAMCUSTOM`, the state mutex is released before invoking guest `sfnread`.
pub fn rw_stream_read(
    state: &Arc<Mutex<RwStreamState>>,
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    dispatch: &DispatchTable,
    stream_va: u32,
    buf_va: u32,
    length: u32,
) -> Result<u32, ExecTrap> {
    let custom_cbs = {
        let mut guard = state.lock().expect("RwStreamState mutex poisoned");
        let Some(entry) = guard.get_mut(stream_va) else {
            return Ok(0);
        };
        match &mut entry.backend {
            RwStreamBackend::NaStream => return Ok(0),
            RwStreamBackend::Memory {
                base_va,
                length: mem_len,
                cursor,
            } => {
                let remaining = mem_len.saturating_sub(*cursor);
                let to_read = length.min(remaining);
                if to_read > 0 {
                    let mut tmp = vec![0u8; to_read as usize];
                    mem.read_bytes(base_va.wrapping_add(*cursor), &mut tmp)?;
                    mem.write_bytes(buf_va, &tmp)?;
                    *cursor = cursor.wrapping_add(to_read);
                    entry.position = *cursor;
                    mem.write_u32(
                        stream_va.wrapping_add(RW_STREAM_OFF_POSITION),
                        entry.position,
                    )?;
                }
                return Ok(to_read);
            }
            RwStreamBackend::File { data, cursor, .. } => {
                let remaining = data.len().saturating_sub(*cursor);
                let to_read = (length as usize).min(remaining);
                if to_read > 0 {
                    mem.write_bytes(buf_va, &data[*cursor..*cursor + to_read])?;
                    *cursor += to_read;
                    entry.position = *cursor as u32;
                    mem.write_u32(
                        stream_va.wrapping_add(RW_STREAM_OFF_POSITION),
                        entry.position,
                    )?;
                }
                return Ok(to_read as u32);
            }
            RwStreamBackend::Custom(cbs) => Some(*cbs),
        }
    };

    if let Some(cbs) = custom_cbs {
        if cbs.sfnread == 0 {
            return Ok(0);
        }
        let read_bytes = dispatch.call_guest(
            ctx,
            mem,
            Abi::Cdecl,
            cbs.sfnread,
            &[cbs.data, buf_va, length],
        )?;
        let mut guard = state.lock().expect("RwStreamState mutex poisoned");
        if let Some(entry) = guard.get_mut(stream_va) {
            entry.position = entry.position.wrapping_add(read_bytes);
            mem.write_u32(
                stream_va.wrapping_add(RW_STREAM_OFF_POSITION),
                entry.position,
            )?;
        }
        return Ok(read_bytes);
    }

    Ok(0)
}

/// Skips `offset` bytes forward in `stream_va` (`RwStreamSkip`).
///
/// For `rwSTREAMCUSTOM`, the state mutex is released before invoking guest `sfnskip`.
pub fn rw_stream_skip(
    state: &Arc<Mutex<RwStreamState>>,
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    dispatch: &DispatchTable,
    stream_va: u32,
    offset: u32,
) -> Result<u32, ExecTrap> {
    let custom_cbs = {
        let mut guard = state.lock().expect("RwStreamState mutex poisoned");
        let Some(entry) = guard.get_mut(stream_va) else {
            return Ok(0);
        };
        match &mut entry.backend {
            RwStreamBackend::NaStream => return Ok(0),
            RwStreamBackend::Memory {
                length: mem_len,
                cursor,
                ..
            } => {
                let remaining = mem_len.saturating_sub(*cursor);
                let step = offset.min(remaining);
                *cursor = cursor.wrapping_add(step);
                entry.position = *cursor;
                mem.write_u32(
                    stream_va.wrapping_add(RW_STREAM_OFF_POSITION),
                    entry.position,
                )?;
                return Ok(stream_va);
            }
            RwStreamBackend::File { data, cursor, .. } => {
                let remaining = data.len().saturating_sub(*cursor);
                let step = (offset as usize).min(remaining);
                *cursor += step;
                entry.position = *cursor as u32;
                mem.write_u32(
                    stream_va.wrapping_add(RW_STREAM_OFF_POSITION),
                    entry.position,
                )?;
                return Ok(stream_va);
            }
            RwStreamBackend::Custom(cbs) => Some(*cbs),
        }
    };

    if let Some(cbs) = custom_cbs {
        if cbs.sfnskip == 0 {
            return Ok(0);
        }
        let ok = dispatch.call_guest(ctx, mem, Abi::Cdecl, cbs.sfnskip, &[cbs.data, offset])?;
        if ok != 0 {
            let mut guard = state.lock().expect("RwStreamState mutex poisoned");
            if let Some(entry) = guard.get_mut(stream_va) {
                entry.position = entry.position.wrapping_add(offset);
                mem.write_u32(
                    stream_va.wrapping_add(RW_STREAM_OFF_POSITION),
                    entry.position,
                )?;
            }
            return Ok(stream_va);
        }
    }

    Ok(0)
}

/// Registers `rw::plcore::RwStream*` native shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<RwStreamState>>) {
    let open_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::plcore::RwStreamOpen",
        Arc::new(move |ctx, mem, _table| {
            let stream_type = RwStreamType::from_u32(read_stack_arg(ctx, mem, 0)?);
            let access_type = RwStreamAccessType::from_u32(read_stack_arg(ctx, mem, 1)?);
            let data_va = read_stack_arg(ctx, mem, 2)?;
            let mut guard = open_state.lock().expect("RwStreamState mutex poisoned");
            let stream_va = rw_stream_open(&mut guard, mem, stream_type, access_type, data_va)?;
            drop(guard);
            return_with_abi(ctx, mem, Abi::Cdecl, stream_va)?;
            Ok(())
        }),
    );

    let close_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::plcore::RwStreamClose",
        Arc::new(move |ctx, mem, dispatch| {
            let stream_va = read_stack_arg(ctx, mem, 0)?;
            let data_va = read_stack_arg(ctx, mem, 1)?;
            let res = rw_stream_close(&close_state, ctx, mem, dispatch, stream_va, data_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, res)?;
            Ok(())
        }),
    );

    let read_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::plcore::RwStreamRead",
        Arc::new(move |ctx, mem, dispatch| {
            let stream_va = read_stack_arg(ctx, mem, 0)?;
            let buf_va = read_stack_arg(ctx, mem, 1)?;
            let length = read_stack_arg(ctx, mem, 2)?;
            let read = rw_stream_read(&read_state, ctx, mem, dispatch, stream_va, buf_va, length)?;
            return_with_abi(ctx, mem, Abi::Cdecl, read)?;
            Ok(())
        }),
    );

    let skip_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::plcore::RwStreamSkip",
        Arc::new(move |ctx, mem, dispatch| {
            let stream_va = read_stack_arg(ctx, mem, 0)?;
            let offset = read_stack_arg(ctx, mem, 1)?;
            let res = rw_stream_skip(&skip_state, ctx, mem, dispatch, stream_va, offset)?;
            return_with_abi(ctx, mem, Abi::Cdecl, res)?;
            Ok(())
        }),
    );
}
