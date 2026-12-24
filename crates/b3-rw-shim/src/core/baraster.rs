//! Portable RenderWare 3.6 `RwRaster` tracking helpers and shims (`baraster`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

/// Base synthetic guest VA for host-allocated `RwRaster` handles.
pub const RASTER_ALLOC_BASE: u32 = 0x0530_0000;
const RASTER_ALLOC_STRIDE: u32 = 0x40;

/// Base guest VA for locked raster pixel staging buffers.
pub const RASTER_LOCK_STAGING_BASE: u32 = 0x0580_0000;
const RASTER_LOCK_STAGING_SIZE: u32 = 0x0080_0000;

/// Guest `RwRaster` byte offset for `cpPixels`.
pub const RW_RASTER_CP_PIXELS_OFFSET: u32 = 0x04;
/// Guest `RwRaster` byte offset for `width`.
pub const RW_RASTER_WIDTH_OFFSET: u32 = 0x0C;
/// Guest `RwRaster` byte offset for `height`.
pub const RW_RASTER_HEIGHT_OFFSET: u32 = 0x10;
/// Guest `RwRaster` byte offset for `depth`.
pub const RW_RASTER_DEPTH_OFFSET: u32 = 0x14;
/// Guest `RwRaster` byte offset for `stride`.
pub const RW_RASTER_STRIDE_OFFSET: u32 = 0x18;
/// Guest `RwRaster` byte offset for packed `cType`/`cFormat`/`cFlags`.
pub const RW_RASTER_FORMAT_OFFSET: u32 = 0x1C;

/// `RwRasterLockMode` write flag.
pub const RW_RASTER_LOCK_WRITE: u32 = 0x01;
/// `RwRasterLockMode` read flag.
pub const RW_RASTER_LOCK_READ: u32 = 0x02;
/// `RwRasterLockMode` no-fetch flag.
pub const RW_RASTER_LOCK_NOFETCH: u32 = 0x04;

/// Host-side record for a portable RenderWare `RwRaster`.
#[derive(Clone, Debug)]
pub struct RwRasterRecord {
    pub va: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub stride: u32,
    pub format: u32,
    pub raster_type: u32,
    pub pixels: Vec<u8>,
    pub locked: bool,
    pub lock_mode: u32,
    pub lock_level: u32,
    pub lock_va: u32,
}

impl RwRasterRecord {
    /// Creates a new zero-initialized raster record.
    pub fn new(va: u32, width: u32, height: u32, depth: u32, flags: u32) -> Self {
        let effective_depth = if depth == 0 { 32 } else { depth };
        let bpp = (effective_depth.max(8) + 7) / 8;
        let stride = width.saturating_mul(bpp);
        let raster_type = flags & 0xFF;
        let format = flags & !0xFF;
        let byte_len = (stride as usize).saturating_mul(height as usize);
        Self {
            va,
            width,
            height,
            depth: effective_depth,
            stride,
            format,
            raster_type,
            pixels: vec![0u8; byte_len],
            locked: false,
            lock_mode: 0,
            lock_level: 0,
            lock_va: 0,
        }
    }

    /// Mirrors raster dimensions and format into guest RAM at `self.va`.
    pub fn mirror_to_guest(&self, mem: &GuestMemory) -> Result<(), MemFault> {
        mem.write_u32(self.va.wrapping_add(RW_RASTER_CP_PIXELS_OFFSET), self.lock_va)?;
        mem.write_u32(self.va.wrapping_add(RW_RASTER_WIDTH_OFFSET), self.width)?;
        mem.write_u32(self.va.wrapping_add(RW_RASTER_HEIGHT_OFFSET), self.height)?;
        mem.write_u32(self.va.wrapping_add(RW_RASTER_DEPTH_OFFSET), self.depth)?;
        mem.write_u32(self.va.wrapping_add(RW_RASTER_STRIDE_OFFSET), self.stride)?;
        mem.write_u32(self.va.wrapping_add(RW_RASTER_FORMAT_OFFSET), self.format)?;
        Ok(())
    }
}

/// Side-table tracking portable [`RwRasterRecord`] handles.
#[derive(Clone, Debug)]
pub struct RwRasterState {
    rasters: HashMap<u32, RwRasterRecord>,
    alloc_cursor: u32,
    staging_cursor: u32,
}

impl Default for RwRasterState {
    fn default() -> Self {
        Self::new()
    }
}

impl RwRasterState {
    /// Creates an empty [`RwRasterState`].
    pub fn new() -> Self {
        Self {
            rasters: HashMap::new(),
            alloc_cursor: RASTER_ALLOC_BASE,
            staging_cursor: 0,
        }
    }

    fn alloc_va(&mut self) -> u32 {
        let va = self.alloc_cursor;
        self.alloc_cursor = self.alloc_cursor.wrapping_add(RASTER_ALLOC_STRIDE);
        va
    }

    fn alloc_staging(&mut self, len: u32) -> Option<u32> {
        let align = 15u32;
        let aligned = self.staging_cursor.checked_add(align)? & !align;
        let end = aligned.checked_add(len.max(16))?;
        if end > RASTER_LOCK_STAGING_SIZE {
            return None;
        }
        self.staging_cursor = end;
        Some(RASTER_LOCK_STAGING_BASE.wrapping_add(aligned))
    }

    /// Creates a new raster and returns its synthetic VA.
    pub fn create(&mut self, width: u32, height: u32, depth: u32, flags: u32) -> u32 {
        let va = self.alloc_va();
        self.rasters.insert(va, RwRasterRecord::new(va, width, height, depth, flags));
        va
    }

    /// Destroys a raster by VA.
    pub fn destroy(&mut self, va: u32) -> bool {
        self.rasters.remove(&va).is_some()
    }

    /// Returns an immutable reference to a raster record.
    pub fn get(&self, va: u32) -> Option<&RwRasterRecord> {
        self.rasters.get(&va)
    }

    /// Returns a mutable reference to a raster record.
    pub fn get_mut(&mut self, va: u32) -> Option<&mut RwRasterRecord> {
        self.rasters.get_mut(&va)
    }

    /// Returns the number of tracked rasters.
    pub fn len(&self) -> usize {
        self.rasters.len()
    }

    /// Returns `true` if no rasters are tracked.
    pub fn is_empty(&self) -> bool {
        self.rasters.is_empty()
    }
}

/// Registers portable RenderWare `RwRaster` shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<RwRasterState>>) {
    // RwRasterCreate(width, height, depth, flags) -> RwRaster*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwRasterCreate",
        Arc::new(move |ctx, mem, _table| {
            let width = read_stack_arg(ctx, mem, 0)?;
            let height = read_stack_arg(ctx, mem, 1)?;
            let depth = read_stack_arg(ctx, mem, 2)?;
            let flags = read_stack_arg(ctx, mem, 3)?;
            let (va, rec) = {
                let mut guard = s.lock().expect("RwRasterState mutex poisoned");
                let va = guard.create(width, height, depth, flags);
                let rec = guard.get(va).cloned().expect("raster just created");
                (va, rec)
            };
            rec.mirror_to_guest(mem)?;
            return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            Ok(())
        }),
    );

    // RwRasterDestroy(raster) -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwRasterDestroy",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let ok = s.lock().expect("RwRasterState mutex poisoned").destroy(va);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwRasterLock(raster, level, lockMode) -> RwUInt8*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwRasterLock",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let level = read_stack_arg(ctx, mem, 1)?;
            let lock_mode = read_stack_arg(ctx, mem, 2)?;
            let (lock_va, snapshot) = {
                let mut guard = s.lock().expect("RwRasterState mutex poisoned");
                let Some(existing) = guard.get(va) else {
                    return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                    return Ok(());
                };
                let needed = existing.pixels.len() as u32;
                let lock_va = if existing.lock_va != 0 {
                    existing.lock_va
                } else {
                    match guard.alloc_staging(needed) {
                        Some(addr) => addr,
                        None => {
                            return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                            return Ok(());
                        }
                    }
                };
                let rec = guard.get_mut(va).expect("raster present");
                rec.lock_va = lock_va;
                rec.locked = true;
                rec.lock_mode = lock_mode;
                rec.lock_level = level;
                let snap = if (lock_mode & RW_RASTER_LOCK_NOFETCH) == 0 && !rec.pixels.is_empty() {
                    Some(rec.pixels.clone())
                } else {
                    None
                };
                (lock_va, snap)
            };
            if let Some(bytes) = snapshot {
                mem.write_bytes(lock_va, &bytes)?;
            }
            mem.write_u32(va.wrapping_add(RW_RASTER_CP_PIXELS_OFFSET), lock_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, lock_va)?;
            Ok(())
        }),
    );

    // RwRasterUnlock(raster) -> RwRaster*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwRasterUnlock",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let readback = {
                let mut guard = s.lock().expect("RwRasterState mutex poisoned");
                let Some(rec) = guard.get_mut(va) else {
                    return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                    return Ok(());
                };
                let info = if rec.locked
                    && (rec.lock_mode & RW_RASTER_LOCK_WRITE) != 0
                    && rec.lock_va != 0
                    && !rec.pixels.is_empty()
                {
                    Some((rec.lock_va, rec.pixels.len()))
                } else {
                    None
                };
                rec.locked = false;
                rec.lock_mode = 0;
                info
            };
            if let Some((addr, len)) = readback {
                let mut buf = vec![0u8; len];
                mem.read_bytes(addr, &mut buf)?;
                if let Some(rec) = s.lock().expect("RwRasterState mutex poisoned").get_mut(va) {
                    rec.pixels = buf;
                }
            }
            mem.write_u32(va.wrapping_add(RW_RASTER_CP_PIXELS_OFFSET), 0)?;
            return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            Ok(())
        }),
    );

    // RwRasterGetWidth / Height / Depth / Stride / Format
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwRasterGetWidth",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let v = s.lock().expect("RwRasterState mutex poisoned").get(va).map_or(0, |r| r.width);
            return_with_abi(ctx, mem, Abi::Cdecl, v)?;
            Ok(())
        }),
    );

    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwRasterGetHeight",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let v = s.lock().expect("RwRasterState mutex poisoned").get(va).map_or(0, |r| r.height);
            return_with_abi(ctx, mem, Abi::Cdecl, v)?;
            Ok(())
        }),
    );

    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwRasterGetDepth",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let v = s.lock().expect("RwRasterState mutex poisoned").get(va).map_or(0, |r| r.depth);
            return_with_abi(ctx, mem, Abi::Cdecl, v)?;
            Ok(())
        }),
    );

    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwRasterGetStride",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let v = s.lock().expect("RwRasterState mutex poisoned").get(va).map_or(0, |r| r.stride);
            return_with_abi(ctx, mem, Abi::Cdecl, v)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::core::RwRasterGetFormat",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let v = state.lock().expect("RwRasterState mutex poisoned").get(va).map_or(0, |r| r.format);
            return_with_abi(ctx, mem, Abi::Cdecl, v)?;
            Ok(())
        }),
    );
}
