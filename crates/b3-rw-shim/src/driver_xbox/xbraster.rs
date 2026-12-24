//! RenderWare 3.6 Xbox raster side-table, lock/unlock, clear, camera, and present shims.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_gpu_bridge::texture::XboxTexFormat;
use b3_platform::gpu::TextureId;
use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

use super::RwDriverState;

/// Guest `RwRaster` byte offset for `cpPixels` (`u32` guest VA when locked).
pub const RW_RASTER_CP_PIXELS_OFFSET: u32 = 0x04;
/// Guest `RwRaster` byte offset for `width` (`u32`).
pub const RW_RASTER_WIDTH_OFFSET: u32 = 0x0C;
/// Guest `RwRaster` byte offset for `height` (`u32`).
pub const RW_RASTER_HEIGHT_OFFSET: u32 = 0x10;
/// Guest `RwRaster` byte offset for `depth` (`u32` bits per pixel).
pub const RW_RASTER_DEPTH_OFFSET: u32 = 0x14;
/// Guest `RwRaster` byte offset for `stride` (`u32` bytes per row).
pub const RW_RASTER_STRIDE_OFFSET: u32 = 0x18;
/// Guest `RwRaster` byte offset for `cType` / `cFormat` / `cFlags` packed word.
pub const RW_RASTER_FORMAT_OFFSET: u32 = 0x1C;

/// Base guest VA for synthetic locked-raster staging buffers.
pub const RASTER_STAGING_BASE: u32 = 0x0400_0000;
/// Capacity of the synthetic locked-raster staging region (16 MiB).
pub const RASTER_STAGING_SIZE: u32 = 0x0100_0000;

/// RenderWare `RwRasterLockMode` bit flags.
#[allow(non_snake_case)]
pub mod RwRasterLockMode {
    pub const WRITE: u32 = 0x01;
    pub const READ: u32 = 0x02;
    pub const NOFETCH: u32 = 0x04;
    pub const RAW: u32 = 0x08;
}

/// RenderWare `RwRasterType` constants.
#[allow(non_snake_case)]
pub mod RwRasterType {
    pub const NORMAL: u32 = 0x00;
    pub const ZBUFFER: u32 = 0x01;
    pub const CAMERA: u32 = 0x02;
    pub const TEXTURE: u32 = 0x04;
    pub const CAMERATEXTURE: u32 = 0x05;
    pub const MASK: u32 = 0x07;
    pub const DONTALLOCATE: u32 = 0x80;
}

/// RenderWare `RwRasterFormat` constants (masked by `0x0F00` / `0x000F`).
#[allow(non_snake_case)]
pub mod RwRasterFormat {
    pub const DEFAULT: u32 = 0x0000;
    pub const C1555: u32 = 0x0100;
    pub const C565: u32 = 0x0200;
    pub const C4444: u32 = 0x0300;
    pub const LUM8: u32 = 0x0400;
    pub const C8888: u32 = 0x0500;
    pub const C888: u32 = 0x0600;
    pub const D16: u32 = 0x0700;
    pub const D24: u32 = 0x0800;
    pub const D32: u32 = 0x0900;
    pub const C555: u32 = 0x0A00;
    pub const PIXELFORMATMASK: u32 = 0x0F00;
    pub const PAL4: u32 = 0x2000;
    pub const PAL8: u32 = 0x4000;
    pub const MIPMAP: u32 = 0x8000;
}

/// RenderWare `RwCameraClearMode` bit flags.
#[allow(non_snake_case)]
pub mod RwCameraClearMode {
    pub const CLEARIMAGE: u32 = 0x01;
    pub const CLEARZ: u32 = 0x02;
    pub const CLEARSTENCIL: u32 = 0x04;
}

/// Computes the byte stride for a linear raster row.
pub fn rw_raster_stride(width: u32, depth: u32) -> u32 {
    let bpp = (depth.max(8) + 7) / 8;
    width.saturating_mul(bpp)
}

/// Infers bits-per-pixel from a RenderWare raster format word.
pub fn rw_format_to_depth(format: u32) -> u32 {
    if (format & RwRasterFormat::PAL8) != 0 {
        return 8;
    }
    if (format & RwRasterFormat::PAL4) != 0 {
        return 4;
    }
    match format & RwRasterFormat::PIXELFORMATMASK {
        RwRasterFormat::C1555
        | RwRasterFormat::C565
        | RwRasterFormat::C4444
        | RwRasterFormat::C555
        | RwRasterFormat::D16 => 16,
        RwRasterFormat::LUM8 => 8,
        RwRasterFormat::C8888 | RwRasterFormat::C888 | RwRasterFormat::D24 | RwRasterFormat::D32 => {
            32
        }
        _ => 32,
    }
}

/// Maps a RenderWare raster format word to an [`XboxTexFormat`].
pub fn rw_raster_format_to_xbox(format: u32) -> XboxTexFormat {
    if (format & RwRasterFormat::PAL8) != 0 {
        return XboxTexFormat::P8;
    }
    match format & RwRasterFormat::PIXELFORMATMASK {
        RwRasterFormat::C1555 | RwRasterFormat::C555 => XboxTexFormat::A1R5G5B5,
        RwRasterFormat::C565 => XboxTexFormat::R5G6B5,
        RwRasterFormat::C4444 => XboxTexFormat::A4R4G4B4,
        RwRasterFormat::C888 => XboxTexFormat::X8R8G8B8,
        _ => XboxTexFormat::A8R8G8B8,
    }
}

/// Host-side extension record for a guest `RwRaster` object.
#[derive(Clone, Debug)]
pub struct XboxRasterExt {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub stride: u32,
    pub format: u32,
    pub raster_type: u32,
    pub tex_format: XboxTexFormat,
    pub pixels: Vec<u8>,
    pub lock_va: u32,
    pub locked: bool,
    pub lock_mode: u32,
    pub lock_level: u32,
    pub gpu_texture: Option<TextureId>,
    pub dirty: bool,
    pub palette_bgra: Option<[[u8; 4]; 256]>,
}

impl XboxRasterExt {
    /// Creates a new zero-initialized raster extension record.
    pub fn new(width: u32, height: u32, depth: u32, format: u32, raster_type: u32) -> Self {
        let effective_depth = if depth == 0 {
            rw_format_to_depth(format)
        } else {
            depth
        };
        let stride = rw_raster_stride(width, effective_depth);
        let byte_len = (stride as usize).saturating_mul(height as usize);
        let dont_alloc = (raster_type & RwRasterType::DONTALLOCATE) != 0;
        let pixels = if dont_alloc {
            Vec::new()
        } else {
            vec![0u8; byte_len]
        };

        Self {
            width,
            height,
            depth: effective_depth,
            stride,
            format,
            raster_type,
            tex_format: rw_raster_format_to_xbox(format),
            pixels,
            lock_va: 0,
            locked: false,
            lock_mode: 0,
            lock_level: 0,
            gpu_texture: None,
            dirty: true,
            palette_bgra: None,
        }
    }

    /// Fills the CPU-side backing buffer with a 32-bit packed pixel color value.
    pub fn clear_color(&mut self, color: u32) {
        if self.pixels.is_empty() {
            return;
        }
        let bytes = color.to_le_bytes();
        match self.depth {
            32 => {
                for px in self.pixels.chunks_exact_mut(4) {
                    px.copy_from_slice(&bytes);
                }
            }
            16 => {
                let lo = (color & 0xFFFF) as u16;
                let le = lo.to_le_bytes();
                for px in self.pixels.chunks_exact_mut(2) {
                    px.copy_from_slice(&le);
                }
            }
            _ => {
                self.pixels.fill(bytes[0]);
            }
        }
        self.dirty = true;
    }

    /// Total byte size of the base mip backing buffer.
    pub fn byte_len(&self) -> usize {
        self.pixels.len()
    }
}

/// Side-table of [`XboxRasterExt`] records keyed by guest `RwRaster` VA, plus camera/frame state.
#[derive(Clone, Debug)]
pub struct XboxRasterTable {
    entries: HashMap<u32, XboxRasterExt>,
    staging_cursor: u32,
    pub active_camera_va: u32,
    pub last_clear_color: Option<u32>,
    pub last_clear_mode: u32,
    pub frame_count: u64,
    pub present_count: u64,
}

impl Default for XboxRasterTable {
    fn default() -> Self {
        Self::new()
    }
}

impl XboxRasterTable {
    /// Creates an empty [`XboxRasterTable`].
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            staging_cursor: 0,
            active_camera_va: 0,
            last_clear_color: None,
            last_clear_mode: 0,
            frame_count: 0,
            present_count: 0,
        }
    }

    /// Inserts or replaces the extension record for `raster_va`.
    pub fn insert(&mut self, raster_va: u32, ext: XboxRasterExt) {
        self.entries.insert(raster_va, ext);
    }

    /// Looks up the extension record for `raster_va`.
    pub fn get(&self, raster_va: u32) -> Option<&XboxRasterExt> {
        self.entries.get(&raster_va)
    }

    /// Looks up a mutable extension record for `raster_va`.
    pub fn get_mut(&mut self, raster_va: u32) -> Option<&mut XboxRasterExt> {
        self.entries.get_mut(&raster_va)
    }

    /// Removes and returns the extension record for `raster_va`.
    pub fn remove(&mut self, raster_va: u32) -> Option<XboxRasterExt> {
        self.entries.remove(&raster_va)
    }

    /// Returns the number of tracked rasters.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no rasters are currently tracked.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterates immutably over all tracked `(raster_va, ext)` pairs.
    pub fn iter(&self) -> impl Iterator<Item = (&u32, &XboxRasterExt)> {
        self.entries.iter()
    }

    /// Iterates mutably over all tracked `(raster_va, ext)` pairs.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&u32, &mut XboxRasterExt)> {
        self.entries.iter_mut()
    }

    /// Allocates an aligned staging buffer inside guest RAM for locked raster pixels.
    pub fn alloc_staging(&mut self, size: u32) -> Option<u32> {
        let align_mask = 15u32;
        let aligned = self.staging_cursor.checked_add(align_mask)? & !align_mask;
        let end = aligned.checked_add(size.max(16))?;
        if end > RASTER_STAGING_SIZE {
            return None;
        }
        self.staging_cursor = end;
        Some(RASTER_STAGING_BASE.wrapping_add(aligned))
    }

    /// Resets the staging bump allocator cursor.
    pub fn reset_staging(&mut self) {
        self.staging_cursor = 0;
    }

    /// Removes all tracked rasters and resets staging.
    pub fn clear_all(&mut self) {
        self.entries.clear();
        self.staging_cursor = 0;
    }
}

/// Mirrors `width`, `height`, `depth`, and `stride` into guest `RwRaster` (`+0x0C`..`+0x18`).
pub fn mirror_raster_to_guest(
    mem: &GuestMemory,
    raster_va: u32,
    ext: &XboxRasterExt,
) -> Result<(), MemFault> {
    mem.write_u32(raster_va.wrapping_add(RW_RASTER_WIDTH_OFFSET), ext.width)?;
    mem.write_u32(raster_va.wrapping_add(RW_RASTER_HEIGHT_OFFSET), ext.height)?;
    mem.write_u32(raster_va.wrapping_add(RW_RASTER_DEPTH_OFFSET), ext.depth)?;
    mem.write_u32(raster_va.wrapping_add(RW_RASTER_STRIDE_OFFSET), ext.stride)?;
    mem.write_u32(raster_va.wrapping_add(RW_RASTER_FORMAT_OFFSET), ext.format)?;
    Ok(())
}

/// Reads `width`, `height`, `depth`, `stride` from guest `RwRaster` (`+0x0C`..`+0x18`).
pub fn read_guest_raster_dims(mem: &GuestMemory, raster_va: u32) -> Result<(u32, u32, u32, u32), MemFault> {
    let w = mem.read_u32(raster_va.wrapping_add(RW_RASTER_WIDTH_OFFSET))?;
    let h = mem.read_u32(raster_va.wrapping_add(RW_RASTER_HEIGHT_OFFSET))?;
    let d = mem.read_u32(raster_va.wrapping_add(RW_RASTER_DEPTH_OFFSET))?;
    let s = mem.read_u32(raster_va.wrapping_add(RW_RASTER_STRIDE_OFFSET))?;
    Ok((w, h, d, s))
}

/// Registers all RenderWare Xbox raster, camera, and present shims in `table`.
pub fn register(
    table: &mut DispatchTable,
    rasters: Arc<Mutex<XboxRasterTable>>,
    _state: Arc<Mutex<RwDriverState>>,
) {
    // RasterCreate(raster_va, width, height, depth, flags) -> 1/0
    let create_rasters = Arc::clone(&rasters);
    table.register_native_symbol(
        "rw::driver_xbox::RasterCreate",
        Arc::new(move |ctx, mem, _table| {
            let raster_va = read_stack_arg(ctx, mem, 0)?;
            let width = read_stack_arg(ctx, mem, 1)?;
            let height = read_stack_arg(ctx, mem, 2)?;
            let depth = read_stack_arg(ctx, mem, 3)?;
            let flags = read_stack_arg(ctx, mem, 4)?;
            if raster_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }

            let raster_type = flags & 0xFF;
            let format = flags & !0xFF;
            let ext = XboxRasterExt::new(width, height, depth, format, raster_type);
            mirror_raster_to_guest(mem, raster_va, &ext)?;
            mem.write_u32(raster_va.wrapping_add(RW_RASTER_CP_PIXELS_OFFSET), 0)?;

            create_rasters
                .lock()
                .expect("XboxRasterTable mutex poisoned")
                .insert(raster_va, ext);
            return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );

    // RasterDestroy(raster_va) -> 1
    let destroy_rasters = Arc::clone(&rasters);
    table.register_native_symbol(
        "rw::driver_xbox::RasterDestroy",
        Arc::new(move |ctx, mem, _table| {
            let raster_va = read_stack_arg(ctx, mem, 0)?;
            if raster_va != 0 {
                let _ = mem.write_u32(raster_va.wrapping_add(RW_RASTER_CP_PIXELS_OFFSET), 0);
                destroy_rasters
                    .lock()
                    .expect("XboxRasterTable mutex poisoned")
                    .remove(raster_va);
            }
            return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );

    // RasterLock(raster_va, level, lock_mode) -> guest pixel ptr
    let lock_rasters = Arc::clone(&rasters);
    table.register_native_symbol(
        "rw::driver_xbox::RasterLock",
        Arc::new(move |ctx, mem, _table| {
            let raster_va = read_stack_arg(ctx, mem, 0)?;
            let level = read_stack_arg(ctx, mem, 1)?;
            let lock_mode = read_stack_arg(ctx, mem, 2)?;
            if raster_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }

            let (lock_va, upload_snapshot) = {
                let mut guard = lock_rasters
                    .lock()
                    .expect("XboxRasterTable mutex poisoned");
                let Some(ext) = guard.get(raster_va) else {
                    return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                    return Ok(());
                };
                let needed_len = ext.pixels.len() as u32;
                let existing_va = ext.lock_va;
                let alloc_va = if existing_va != 0 {
                    existing_va
                } else {
                    match guard.alloc_staging(needed_len) {
                        Some(va) => va,
                        None => {
                            return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                            return Ok(());
                        }
                    }
                };
                let ext = guard.get_mut(raster_va).expect("raster present");
                ext.lock_va = alloc_va;
                ext.locked = true;
                ext.lock_mode = lock_mode;
                ext.lock_level = level;
                let snapshot = if (lock_mode & RwRasterLockMode::NOFETCH) == 0 {
                    Some(ext.pixels.clone())
                } else {
                    None
                };
                (alloc_va, snapshot)
            };

            if let Some(bytes) = upload_snapshot
                && !bytes.is_empty()
            {
                mem.write_bytes(lock_va, &bytes)?;
            }
            mem.write_u32(raster_va.wrapping_add(RW_RASTER_CP_PIXELS_OFFSET), lock_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, lock_va)?;
            Ok(())
        }),
    );

    // RasterUnlock(raster_va) -> raster_va
    let unlock_rasters = Arc::clone(&rasters);
    table.register_native_symbol(
        "rw::driver_xbox::RasterUnlock",
        Arc::new(move |ctx, mem, _table| {
            let raster_va = read_stack_arg(ctx, mem, 0)?;
            if raster_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }

            let readback = {
                let mut guard = unlock_rasters
                    .lock()
                    .expect("XboxRasterTable mutex poisoned");
                let Some(ext) = guard.get_mut(raster_va) else {
                    return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                    return Ok(());
                };
                let info = if ext.locked
                    && (ext.lock_mode & RwRasterLockMode::WRITE) != 0
                    && ext.lock_va != 0
                    && !ext.pixels.is_empty()
                {
                    Some((ext.lock_va, ext.pixels.len()))
                } else {
                    None
                };
                ext.locked = false;
                ext.lock_mode = 0;
                info
            };

            if let Some((va, len)) = readback {
                let mut buf = vec![0u8; len];
                mem.read_bytes(va, &mut buf)?;
                let mut guard = unlock_rasters
                    .lock()
                    .expect("XboxRasterTable mutex poisoned");
                if let Some(ext) = guard.get_mut(raster_va) {
                    ext.pixels = buf;
                    ext.dirty = true;
                }
            }
            mem.write_u32(raster_va.wrapping_add(RW_RASTER_CP_PIXELS_OFFSET), 0)?;
            return_with_abi(ctx, mem, Abi::Cdecl, raster_va)?;
            Ok(())
        }),
    );

    // RasterClear(raster_va, color) -> 1/0
    let clear_rasters = Arc::clone(&rasters);
    table.register_native_symbol(
        "rw::driver_xbox::RasterClear",
        Arc::new(move |ctx, mem, _table| {
            let raster_va = read_stack_arg(ctx, mem, 0)?;
            let color = read_stack_arg(ctx, mem, 1)?;
            let mut guard = clear_rasters
                .lock()
                .expect("XboxRasterTable mutex poisoned");
            guard.last_clear_color = Some(color);
            let ok = if let Some(ext) = guard.get_mut(raster_va) {
                ext.clear_color(color);
                true
            } else {
                raster_va != 0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // CameraClear(camera_va, color_ptr, mode) -> camera_va
    let cam_clear_rasters = Arc::clone(&rasters);
    table.register_native_symbol(
        "rw::driver_xbox::CameraClear",
        Arc::new(move |ctx, mem, _table| {
            let camera_va = read_stack_arg(ctx, mem, 0)?;
            let color_ptr = read_stack_arg(ctx, mem, 1)?;
            let mode = read_stack_arg(ctx, mem, 2)?;
            let color = if color_ptr != 0 {
                let r = mem.read_u8(color_ptr)?;
                let g = mem.read_u8(color_ptr.wrapping_add(1))?;
                let b = mem.read_u8(color_ptr.wrapping_add(2))?;
                let a = mem.read_u8(color_ptr.wrapping_add(3))?;
                u32::from_le_bytes([b, g, r, a])
            } else {
                0xFF00_0000
            };
            let mut guard = cam_clear_rasters
                .lock()
                .expect("XboxRasterTable mutex poisoned");
            guard.last_clear_color = Some(color);
            guard.last_clear_mode = mode;
            return_with_abi(ctx, mem, Abi::Cdecl, camera_va)?;
            Ok(())
        }),
    );

    // CameraBeginUpdate(camera_va) -> camera_va
    let cam_begin_rasters = Arc::clone(&rasters);
    table.register_native_symbol(
        "rw::driver_xbox::CameraBeginUpdate",
        Arc::new(move |ctx, mem, _table| {
            let camera_va = read_stack_arg(ctx, mem, 0)?;
            let mut guard = cam_begin_rasters
                .lock()
                .expect("XboxRasterTable mutex poisoned");
            guard.active_camera_va = camera_va;
            return_with_abi(ctx, mem, Abi::Cdecl, camera_va)?;
            Ok(())
        }),
    );

    // CameraEndUpdate(camera_va) -> camera_va
    let cam_end_rasters = Arc::clone(&rasters);
    table.register_native_symbol(
        "rw::driver_xbox::CameraEndUpdate",
        Arc::new(move |ctx, mem, _table| {
            let camera_va = read_stack_arg(ctx, mem, 0)?;
            let mut guard = cam_end_rasters
                .lock()
                .expect("XboxRasterTable mutex poisoned");
            guard.active_camera_va = 0;
            guard.frame_count = guard.frame_count.saturating_add(1);
            return_with_abi(ctx, mem, Abi::Cdecl, camera_va)?;
            Ok(())
        }),
    );

    // RasterShowRaster(raster_va, dev_va, flags) -> raster_va
    table.register_native_symbol(
        "rw::driver_xbox::RasterShowRaster",
        Arc::new(move |ctx, mem, _table| {
            let raster_va = read_stack_arg(ctx, mem, 0)?;
            let mut guard = rasters.lock().expect("XboxRasterTable mutex poisoned");
            guard.present_count = guard.present_count.saturating_add(1);
            return_with_abi(ctx, mem, Abi::Cdecl, raster_va)?;
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::{CpuContext, DefaultMode, SymbolDef, SymbolManifest};

    fn bind_sym(table: &mut DispatchTable, key: &str, va: u32) {
        let manifest = SymbolManifest {
            symbols: vec![SymbolDef {
                key: key.into(),
                va,
                size: 0x10,
                module: "rwcore".into(),
                abi: Abi::Cdecl,
                default_mode: DefaultMode::NativeRust,
            }],
        };
        table.bind_manifest(&manifest);
    }

    #[test]
    fn raster_create_mirrors_dims_and_lock_unlock_roundtrips_pixels() {
        let mem = GuestMemory::new();
        let mut table = DispatchTable::new();
        let state = Arc::new(Mutex::new(RwDriverState::new()));
        let rasters = Arc::new(Mutex::new(XboxRasterTable::new()));
        register(&mut table, Arc::clone(&rasters), state);

        let create_va = 0x0041_0000;
        let lock_va = 0x0041_0010;
        let unlock_va = 0x0041_0020;
        let clear_va = 0x0041_0030;
        let destroy_va = 0x0041_0040;
        bind_sym(&mut table, "rw::driver_xbox::RasterCreate", create_va);
        bind_sym(&mut table, "rw::driver_xbox::RasterLock", lock_va);
        bind_sym(&mut table, "rw::driver_xbox::RasterUnlock", unlock_va);
        bind_sym(&mut table, "rw::driver_xbox::RasterClear", clear_va);
        bind_sym(&mut table, "rw::driver_xbox::RasterDestroy", destroy_va);

        let mut ctx = CpuContext::new(0x0010_0000, 0x0030_0000);
        let raster_va = 0x0021_0000;
        let flags = RwRasterFormat::C8888 | RwRasterType::TEXTURE;
        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, create_va, &[raster_va, 4, 4, 32, flags])
                .unwrap(),
            1
        );

        let (w, h, d, s) = read_guest_raster_dims(&mem, raster_va).unwrap();
        assert_eq!((w, h, d, s), (4, 4, 32, 16));

        let px_ptr = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Cdecl,
                lock_va,
                &[raster_va, 0, RwRasterLockMode::WRITE | RwRasterLockMode::READ],
            )
            .unwrap();
        assert_ne!(px_ptr, 0);
        assert_eq!(
            mem.read_u32(raster_va + RW_RASTER_CP_PIXELS_OFFSET).unwrap(),
            px_ptr
        );
        mem.write_u32(px_ptr, 0xDEAD_BEEF).unwrap();

        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, unlock_va, &[raster_va])
                .unwrap(),
            raster_va
        );
        assert_eq!(
            mem.read_u32(raster_va + RW_RASTER_CP_PIXELS_OFFSET).unwrap(),
            0
        );
        {
            let guard = rasters.lock().unwrap();
            let ext = guard.get(raster_va).unwrap();
            assert_eq!(&ext.pixels[0..4], &0xDEAD_BEEFu32.to_le_bytes());
        }

        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, clear_va, &[raster_va, 0x1122_3344])
                .unwrap(),
            1
        );
        assert_eq!(
            &rasters.lock().unwrap().get(raster_va).unwrap().pixels[0..4],
            &0x1122_3344u32.to_le_bytes()
        );

        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, destroy_va, &[raster_va])
                .unwrap(),
            1
        );
        assert!(rasters.lock().unwrap().is_empty());
    }
}
