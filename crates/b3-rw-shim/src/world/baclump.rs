//! RenderWare 3.6 `RpAtomic` and `RpClump` lifecycle and binary stream reader.

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

use super::WorldState;
use super::bageomet::{RW_ID_GEOMETRY, RW_ID_GEOMETRYLIST, RpGeometry};
use super::bamateri::{RW_CHUNK_HEADER_SIZE, RW_ID_STRUCT, RwChunkHeader};

/// RenderWare binary stream chunk ID for `RpClump`.
pub const RW_ID_CLUMP: u32 = 0x0010;
/// RenderWare binary stream chunk ID for `RwFrameList`.
pub const RW_ID_FRAMELIST: u32 = 0x000E;
/// RenderWare binary stream chunk ID for `RpAtomic`.
pub const RW_ID_ATOMIC: u32 = 0x0014;

/// Size in bytes of a single serialized frame entry in `rwID_FRAMELIST`.
pub const RW_FRAME_RECORD_SIZE: usize = 56;

/// Parsed frame entry from a `rwID_FRAMELIST` chunk.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RwFrameRecord {
    /// Right basis vector.
    pub right: [f32; 3],
    /// Up basis vector.
    pub up: [f32; 3],
    /// At basis vector.
    pub at: [f32; 3],
    /// Translation vector.
    pub pos: [f32; 3],
    /// Index of the parent frame in the list, or `-1` for a root frame.
    pub parent_index: i32,
    /// Frame matrix flags.
    pub flags: u32,
}

impl Default for RwFrameRecord {
    fn default() -> Self {
        Self {
            right: [1.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            at: [0.0, 0.0, 1.0],
            pos: [0.0, 0.0, 0.0],
            parent_index: -1,
            flags: 0,
        }
    }
}

impl RwFrameRecord {
    /// Parses a 56-byte frame record from `data`.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < RW_FRAME_RECORD_SIZE {
            return None;
        }
        let read_f = |off: usize| -> Option<f32> {
            Some(f32::from_le_bytes(data[off..off + 4].try_into().ok()?))
        };
        Some(Self {
            right: [read_f(0)?, read_f(4)?, read_f(8)?],
            up: [read_f(12)?, read_f(16)?, read_f(20)?],
            at: [read_f(24)?, read_f(28)?, read_f(32)?],
            pos: [read_f(36)?, read_f(40)?, read_f(44)?],
            parent_index: i32::from_le_bytes(data[48..52].try_into().ok()?),
            flags: u32::from_le_bytes(data[52..56].try_into().ok()?),
        })
    }

    /// Encodes this frame record as 56 little-endian bytes.
    pub fn to_bytes(self) -> [u8; RW_FRAME_RECORD_SIZE] {
        let mut out = [0u8; RW_FRAME_RECORD_SIZE];
        let mut off = 0usize;
        for v in self.right.into_iter().chain(self.up).chain(self.at).chain(self.pos) {
            out[off..off + 4].copy_from_slice(&v.to_le_bytes());
            off += 4;
        }
        out[48..52].copy_from_slice(&self.parent_index.to_le_bytes());
        out[52..56].copy_from_slice(&self.flags.to_le_bytes());
        out
    }
}

/// Clean-room representation of a RenderWare `RpAtomic`.
#[derive(Clone, Debug, PartialEq)]
pub struct RpAtomic {
    /// Guest virtual address handle identifying this atomic.
    pub handle: u32,
    /// Frame index from stream read (when created via `RpClumpStreamRead`).
    pub frame_index: u32,
    /// Attached `RwFrame` guest VA.
    pub frame_va: u32,
    /// Geometry index from stream read.
    pub geometry_index: u32,
    /// Attached `RpGeometry` guest VA.
    pub geometry_va: u32,
    /// Owning `RpClump` guest VA, if any.
    pub clump_va: u32,
    /// Owning `RpWorld` guest VA, if added directly to a world.
    pub world_va: u32,
    /// Optional `RxPipeline` guest VA bound to this atomic.
    pub pipeline_va: u32,
    /// Optional guest render callback VA.
    pub render_callback_va: u32,
    /// Atomic flags (`rpATOMICRENDER`, `rpATOMICCOLLISIONTEST`, etc.).
    pub flags: u32,
}

impl RpAtomic {
    /// Creates a new default atomic.
    pub fn new(handle: u32) -> Self {
        Self {
            handle,
            frame_index: 0,
            frame_va: 0,
            geometry_index: 0,
            geometry_va: 0,
            clump_va: 0,
            world_va: 0,
            pipeline_va: 0,
            render_callback_va: 0,
            flags: 0x05, // rpATOMICCOLLISIONTEST | rpATOMICRENDER
        }
    }

    /// Writes a compact guest-visible atomic stub.
    pub fn write_guest_stub(&self, mem: &GuestMemory) -> Result<(), MemFault> {
        let mut buf = [0u8; 32];
        buf[0..4].copy_from_slice(&self.flags.to_le_bytes());
        buf[4..8].copy_from_slice(&self.frame_va.to_le_bytes());
        buf[8..12].copy_from_slice(&self.geometry_va.to_le_bytes());
        buf[12..16].copy_from_slice(&self.clump_va.to_le_bytes());
        buf[16..20].copy_from_slice(&self.world_va.to_le_bytes());
        buf[20..24].copy_from_slice(&self.pipeline_va.to_le_bytes());
        buf[24..28].copy_from_slice(&self.frame_index.to_le_bytes());
        buf[28..32].copy_from_slice(&self.geometry_index.to_le_bytes());
        mem.write_bytes(self.handle, &buf)
    }
}

/// Clean-room representation of a RenderWare `RpClump`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RpClump {
    /// Guest virtual address handle identifying this clump.
    pub handle: u32,
    /// Frames parsed from `rwID_FRAMELIST`.
    pub frames: Vec<RwFrameRecord>,
    /// Guest VAs allocated for each frame in `frames`.
    pub frame_vas: Vec<u32>,
    /// Guest VAs of geometries parsed from `rwID_GEOMETRYLIST`.
    pub geometry_vas: Vec<u32>,
    /// Guest VAs of atomics belonging to this clump.
    pub atomic_vas: Vec<u32>,
    /// Owning `RpWorld` guest VA, if added to a world.
    pub world_va: u32,
}

impl RpClump {
    /// Creates an empty clump.
    pub fn new(handle: u32) -> Self {
        Self {
            handle,
            ..Self::default()
        }
    }

    /// Writes a compact guest-visible clump stub.
    pub fn write_guest_stub(&self, mem: &GuestMemory) -> Result<(), MemFault> {
        let mut buf = [0u8; 20];
        buf[0..4].copy_from_slice(&(self.atomic_vas.len() as u32).to_le_bytes());
        buf[4..8].copy_from_slice(&(self.frame_vas.len() as u32).to_le_bytes());
        buf[8..12].copy_from_slice(&(self.geometry_vas.len() as u32).to_le_bytes());
        buf[12..16].copy_from_slice(&self.world_va.to_le_bytes());
        let first_atomic = self.atomic_vas.first().copied().unwrap_or(0);
        buf[16..20].copy_from_slice(&first_atomic.to_le_bytes());
        mem.write_bytes(self.handle, &buf)
    }
}

/// Parses a binary `rwID_CLUMP` stream (including `rwID_FRAMELIST`,
/// `rwID_GEOMETRYLIST`, and `rwID_ATOMIC` children) into `state`, returning
/// the new clump handle.
pub fn parse_clump_bytes(data: &[u8], state: &mut WorldState) -> Result<u32, &'static str> {
    let header = RwChunkHeader::parse(data).ok_or("truncated clump header")?;
    if header.chunk_type != RW_ID_CLUMP {
        return Err("expected rwID_CLUMP chunk");
    }
    let payload_end = RW_CHUNK_HEADER_SIZE
        .checked_add(header.chunk_size as usize)
        .ok_or("clump chunk size overflow")?;
    if data.len() < payload_end {
        return Err("truncated clump payload");
    }

    let clump_handle = state.alloc_handle(0x40);
    let mut clump = RpClump::new(clump_handle);
    let mut cursor = RW_CHUNK_HEADER_SIZE;

    while cursor + RW_CHUNK_HEADER_SIZE <= payload_end {
        let child = RwChunkHeader::parse(&data[cursor..]).ok_or("truncated child chunk header")?;
        let child_start = cursor + RW_CHUNK_HEADER_SIZE;
        let child_end = child_start
            .checked_add(child.chunk_size as usize)
            .ok_or("child chunk size overflow")?;
        if child_end > payload_end {
            return Err("truncated child chunk payload");
        }
        let child_data = &data[child_start..child_end];

        match child.chunk_type {
            RW_ID_STRUCT => {
                // Clump struct payload: num_atomics (4), optional num_lights (4), num_cameras (4).
                // Actual atomics are instantiated from rwID_ATOMIC child chunks below.
            }
            RW_ID_FRAMELIST => {
                parse_framelist_chunk(child_data, state, &mut clump)?;
            }
            RW_ID_GEOMETRYLIST => {
                parse_geometrylist_chunk(child_data, state, &mut clump)?;
            }
            RW_ID_ATOMIC => {
                parse_atomic_chunk(child_data, state, &mut clump)?;
            }
            _ => {}
        }

        cursor = child_end;
    }

    state.clumps.insert(clump_handle, clump);
    Ok(clump_handle)
}

fn parse_framelist_chunk(
    data: &[u8],
    state: &mut WorldState,
    clump: &mut RpClump,
) -> Result<(), &'static str> {
    let mut cursor = 0usize;
    while cursor + RW_CHUNK_HEADER_SIZE <= data.len() {
        let child = RwChunkHeader::parse(&data[cursor..]).ok_or("truncated framelist child")?;
        let start = cursor + RW_CHUNK_HEADER_SIZE;
        let end = start
            .checked_add(child.chunk_size as usize)
            .ok_or("framelist child overflow")?;
        if end > data.len() {
            return Err("truncated framelist payload");
        }
        if child.chunk_type == RW_ID_STRUCT {
            let payload = &data[start..end];
            if payload.len() < 4 {
                return Err("framelist struct too short");
            }
            let num_frames = u32::from_le_bytes(
                payload[0..4].try_into().map_err(|_| "framelist count read")?,
            ) as usize;
            let mut off = 4usize;
            for _ in 0..num_frames {
                let frame = RwFrameRecord::parse(payload.get(off..).unwrap_or(&[]))
                    .ok_or("truncated frame record")?;
                let frame_va = state.alloc_handle(0x40);
                clump.frames.push(frame);
                clump.frame_vas.push(frame_va);
                off += RW_FRAME_RECORD_SIZE;
            }
        }
        cursor = end;
    }
    Ok(())
}

fn parse_geometrylist_chunk(
    data: &[u8],
    state: &mut WorldState,
    clump: &mut RpClump,
) -> Result<(), &'static str> {
    let mut cursor = 0usize;
    while cursor + RW_CHUNK_HEADER_SIZE <= data.len() {
        let child = RwChunkHeader::parse(&data[cursor..]).ok_or("truncated geomlist child")?;
        let start = cursor + RW_CHUNK_HEADER_SIZE;
        let end = start
            .checked_add(child.chunk_size as usize)
            .ok_or("geomlist child overflow")?;
        if end > data.len() {
            return Err("truncated geomlist payload");
        }
        if child.chunk_type == RW_ID_GEOMETRY {
            let geom_handle = state.alloc_handle(0x40);
            let mut mat_handles = Vec::new();
            let geom = RpGeometry::from_stream_chunk(&data[cursor..end], geom_handle, &mut || {
                let h = state.alloc_handle(0x40);
                mat_handles.push(h);
                h
            })
            .ok_or("invalid geometry chunk inside geometry list")?;
            for mat in &geom.mat_list.materials {
                state.materials.insert(mat.handle, mat.clone());
            }
            state.geometries.insert(geom_handle, geom);
            clump.geometry_vas.push(geom_handle);
        }
        cursor = end;
    }
    Ok(())
}

fn parse_atomic_chunk(
    data: &[u8],
    state: &mut WorldState,
    clump: &mut RpClump,
) -> Result<(), &'static str> {
    let mut cursor = 0usize;
    while cursor + RW_CHUNK_HEADER_SIZE <= data.len() {
        let child = RwChunkHeader::parse(&data[cursor..]).ok_or("truncated atomic child")?;
        let start = cursor + RW_CHUNK_HEADER_SIZE;
        let end = start
            .checked_add(child.chunk_size as usize)
            .ok_or("atomic child overflow")?;
        if end > data.len() {
            return Err("truncated atomic payload");
        }
        if child.chunk_type == RW_ID_STRUCT {
            let payload = &data[start..end];
            if payload.len() < 16 {
                return Err("atomic struct too short");
            }
            let frame_index =
                u32::from_le_bytes(payload[0..4].try_into().map_err(|_| "frame_index read")?);
            let geometry_index =
                u32::from_le_bytes(payload[4..8].try_into().map_err(|_| "geometry_index read")?);
            let flags = u32::from_le_bytes(payload[8..12].try_into().map_err(|_| "flags read")?);

            let atomic_handle = state.alloc_handle(0x40);
            let mut atomic = RpAtomic::new(atomic_handle);
            atomic.frame_index = frame_index;
            atomic.geometry_index = geometry_index;
            atomic.flags = flags;
            atomic.clump_va = clump.handle;
            atomic.frame_va = clump
                .frame_vas
                .get(frame_index as usize)
                .copied()
                .unwrap_or(0);
            atomic.geometry_va = clump
                .geometry_vas
                .get(geometry_index as usize)
                .copied()
                .unwrap_or(0);

            if atomic.geometry_va != 0
                && let Some(geom) = state.geometries.get_mut(&atomic.geometry_va)
            {
                geom.add_ref();
            }

            state.atomics.insert(atomic_handle, atomic);
            clump.atomic_vas.push(atomic_handle);
        }
        cursor = end;
    }
    Ok(())
}

/// Registers `rw::world::RpAtomic*` and `rw::world::RpClump*` shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<WorldState>>) {
    // RpAtomicCreate() -> atomic_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpAtomicCreate",
            Arc::new(move |cpu, mem, _dispatch| {
                let atomic = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let handle = guard.alloc_handle(0x40);
                    let atomic = RpAtomic::new(handle);
                    guard.atomics.insert(handle, atomic.clone());
                    atomic
                };
                atomic.write_guest_stub(mem)?;
                return_with_abi(cpu, mem, Abi::Cdecl, atomic.handle)?;
                Ok(())
            }),
        );
    }

    // RpAtomicDestroy(atomic_va) -> bool
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpAtomicDestroy",
            Arc::new(move |cpu, mem, _dispatch| {
                let atomic_va = read_stack_arg(cpu, mem, 0)?;
                let removed = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.atomics.remove(&atomic_va).is_some()
                };
                return_with_abi(cpu, mem, Abi::Cdecl, u32::from(removed))?;
                Ok(())
            }),
        );
    }

    // RpAtomicSetGeometry(atomic_va, geom_va, flags) -> atomic_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpAtomicSetGeometry",
            Arc::new(move |cpu, mem, _dispatch| {
                let atomic_va = read_stack_arg(cpu, mem, 0)?;
                let geom_va = read_stack_arg(cpu, mem, 1)?;
                let updated = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    if let Some(geom) = guard.geometries.get_mut(&geom_va) {
                        geom.add_ref();
                    }
                    guard.atomics.get_mut(&atomic_va).map(|a| {
                        a.geometry_va = geom_va;
                        a.clone()
                    })
                };
                if let Some(atomic) = updated {
                    atomic.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, atomic_va)?;
                Ok(())
            }),
        );
    }

    // RpAtomicGetGeometry(atomic_va) -> geom_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpAtomicGetGeometry",
            Arc::new(move |cpu, mem, _dispatch| {
                let atomic_va = read_stack_arg(cpu, mem, 0)?;
                let geom_va = {
                    let guard = state.lock().expect("WorldState mutex poisoned");
                    guard.atomics.get(&atomic_va).map(|a| a.geometry_va).unwrap_or(0)
                };
                return_with_abi(cpu, mem, Abi::Cdecl, geom_va)?;
                Ok(())
            }),
        );
    }

    // RpAtomicSetFrame(atomic_va, frame_va) -> atomic_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpAtomicSetFrame",
            Arc::new(move |cpu, mem, _dispatch| {
                let atomic_va = read_stack_arg(cpu, mem, 0)?;
                let frame_va = read_stack_arg(cpu, mem, 1)?;
                let updated = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.atomics.get_mut(&atomic_va).map(|a| {
                        a.frame_va = frame_va;
                        a.clone()
                    })
                };
                if let Some(atomic) = updated {
                    atomic.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, atomic_va)?;
                Ok(())
            }),
        );
    }

    // RpAtomicGetFrame(atomic_va) -> frame_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpAtomicGetFrame",
            Arc::new(move |cpu, mem, _dispatch| {
                let atomic_va = read_stack_arg(cpu, mem, 0)?;
                let frame_va = {
                    let guard = state.lock().expect("WorldState mutex poisoned");
                    guard.atomics.get(&atomic_va).map(|a| a.frame_va).unwrap_or(0)
                };
                return_with_abi(cpu, mem, Abi::Cdecl, frame_va)?;
                Ok(())
            }),
        );
    }

    // RpAtomicSetPipeline(atomic_va, pipeline_va) -> atomic_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpAtomicSetPipeline",
            Arc::new(move |cpu, mem, _dispatch| {
                let atomic_va = read_stack_arg(cpu, mem, 0)?;
                let pipeline_va = read_stack_arg(cpu, mem, 1)?;
                let updated = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.atomics.get_mut(&atomic_va).map(|a| {
                        a.pipeline_va = pipeline_va;
                        a.clone()
                    })
                };
                if let Some(atomic) = updated {
                    atomic.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, atomic_va)?;
                Ok(())
            }),
        );
    }

    // RpAtomicRender(atomic_va) -> atomic_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpAtomicRender",
            Arc::new(move |cpu, mem, dispatch| {
                let atomic_va = read_stack_arg(cpu, mem, 0)?;
                let (pipeline_va, callback_va) = {
                    let guard = state.lock().expect("WorldState mutex poisoned");
                    guard
                        .atomics
                        .get(&atomic_va)
                        .map(|a| (a.pipeline_va, a.render_callback_va))
                        .unwrap_or((0, 0))
                };
                if pipeline_va != 0 && callback_va != 0 {
                    dispatch.call_guest(cpu, mem, Abi::Cdecl, callback_va, &[pipeline_va, atomic_va])?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, atomic_va)?;
                Ok(())
            }),
        );
    }

    // RpClumpCreate() -> clump_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpClumpCreate",
            Arc::new(move |cpu, mem, _dispatch| {
                let clump = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let handle = guard.alloc_handle(0x40);
                    let clump = RpClump::new(handle);
                    guard.clumps.insert(handle, clump.clone());
                    clump
                };
                clump.write_guest_stub(mem)?;
                return_with_abi(cpu, mem, Abi::Cdecl, clump.handle)?;
                Ok(())
            }),
        );
    }

    // RpClumpDestroy(clump_va) -> bool
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpClumpDestroy",
            Arc::new(move |cpu, mem, _dispatch| {
                let clump_va = read_stack_arg(cpu, mem, 0)?;
                let removed = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    if let Some(clump) = guard.clumps.remove(&clump_va) {
                        for atomic_va in clump.atomic_vas {
                            guard.atomics.remove(&atomic_va);
                        }
                        true
                    } else {
                        false
                    }
                };
                return_with_abi(cpu, mem, Abi::Cdecl, u32::from(removed))?;
                Ok(())
            }),
        );
    }

    // RpClumpAddAtomic(clump_va, atomic_va) -> clump_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpClumpAddAtomic",
            Arc::new(move |cpu, mem, _dispatch| {
                let clump_va = read_stack_arg(cpu, mem, 0)?;
                let atomic_va = read_stack_arg(cpu, mem, 1)?;
                let (clump_snap, atomic_snap) = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let c = guard.clumps.get_mut(&clump_va).map(|clump| {
                        if !clump.atomic_vas.contains(&atomic_va) {
                            clump.atomic_vas.push(atomic_va);
                        }
                        clump.clone()
                    });
                    let a = guard.atomics.get_mut(&atomic_va).map(|atomic| {
                        atomic.clump_va = clump_va;
                        atomic.clone()
                    });
                    (c, a)
                };
                if let Some(c) = clump_snap {
                    c.write_guest_stub(mem)?;
                }
                if let Some(a) = atomic_snap {
                    a.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, clump_va)?;
                Ok(())
            }),
        );
    }

    // RpClumpRemoveAtomic(clump_va, atomic_va) -> clump_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpClumpRemoveAtomic",
            Arc::new(move |cpu, mem, _dispatch| {
                let clump_va = read_stack_arg(cpu, mem, 0)?;
                let atomic_va = read_stack_arg(cpu, mem, 1)?;
                let (clump_snap, atomic_snap) = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let c = guard.clumps.get_mut(&clump_va).map(|clump| {
                        clump.atomic_vas.retain(|&v| v != atomic_va);
                        clump.clone()
                    });
                    let a = guard.atomics.get_mut(&atomic_va).map(|atomic| {
                        if atomic.clump_va == clump_va {
                            atomic.clump_va = 0;
                        }
                        atomic.clone()
                    });
                    (c, a)
                };
                if let Some(c) = clump_snap {
                    c.write_guest_stub(mem)?;
                }
                if let Some(a) = atomic_snap {
                    a.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, clump_va)?;
                Ok(())
            }),
        );
    }

    // RpClumpForAllAtomics(clump_va, callback_va, user_data_va) -> clump_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpClumpForAllAtomics",
            Arc::new(move |cpu, mem, dispatch| {
                let clump_va = read_stack_arg(cpu, mem, 0)?;
                let callback_va = read_stack_arg(cpu, mem, 1)?;
                let user_data_va = read_stack_arg(cpu, mem, 2)?;
                let atomics = {
                    let guard = state.lock().expect("WorldState mutex poisoned");
                    guard
                        .clumps
                        .get(&clump_va)
                        .map(|c| c.atomic_vas.clone())
                        .unwrap_or_default()
                };
                if callback_va != 0 {
                    for atomic_va in atomics {
                        let ret = dispatch.call_guest(
                            cpu,
                            mem,
                            Abi::Cdecl,
                            callback_va,
                            &[atomic_va, user_data_va],
                        )?;
                        if ret == 0 {
                            break;
                        }
                    }
                }
                return_with_abi(cpu, mem, Abi::Cdecl, clump_va)?;
                Ok(())
            }),
        );
    }

    // RpClumpStreamRead(stream_va) -> clump_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpClumpStreamRead",
            Arc::new(move |cpu, mem, _dispatch| {
                let stream_va = read_stack_arg(cpu, mem, 0)?;
                let clump_va = if let Some(header) = RwChunkHeader::read_from_mem(mem, stream_va)?
                    && header.chunk_type == RW_ID_CLUMP
                {
                    let total = RW_CHUNK_HEADER_SIZE + header.chunk_size as usize;
                    let mut buf = vec![0u8; total];
                    mem.read_bytes(stream_va, &mut buf)?;
                    let (handle, clump_snap, atomic_snaps, geom_snaps) = {
                        let mut guard = state.lock().expect("WorldState mutex poisoned");
                        match parse_clump_bytes(&buf, &mut guard) {
                            Ok(h) => {
                                let c = guard.clumps.get(&h).cloned();
                                let atomics: Vec<_> = c
                                    .iter()
                                    .flat_map(|cl| cl.atomic_vas.iter())
                                    .filter_map(|av| guard.atomics.get(av).cloned())
                                    .collect();
                                let geoms: Vec<_> = c
                                    .iter()
                                    .flat_map(|cl| cl.geometry_vas.iter())
                                    .filter_map(|gv| guard.geometries.get(gv).cloned())
                                    .collect();
                                (h, c, atomics, geoms)
                            }
                            Err(_) => (0, None, Vec::new(), Vec::new()),
                        }
                    };
                    for g in geom_snaps {
                        g.write_guest_stub(mem)?;
                    }
                    for a in atomic_snaps {
                        a.write_guest_stub(mem)?;
                    }
                    if let Some(c) = clump_snap {
                        for (frame_va, frame) in c.frame_vas.iter().zip(c.frames.iter()) {
                            mem.write_bytes(*frame_va, &frame.to_bytes())?;
                        }
                        c.write_guest_stub(mem)?;
                    }
                    handle
                } else {
                    0
                };
                return_with_abi(cpu, mem, Abi::Cdecl, clump_va)?;
                Ok(())
            }),
        );
    }
}
