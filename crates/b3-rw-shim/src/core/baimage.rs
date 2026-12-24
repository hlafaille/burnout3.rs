//! Portable RenderWare 3.6 `RwImage` creation and pixel helpers (`baimage`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

/// Base synthetic guest VA for host-allocated `RwImage` handles.
pub const IMAGE_ALLOC_BASE: u32 = 0x0560_0000;
const IMAGE_ALLOC_STRIDE: u32 = 0x40;

/// Host-side record for a RenderWare `RwImage`.
#[derive(Clone, Debug)]
pub struct RwImageRecord {
    pub va: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub stride: u32,
    pub pixels: Vec<u8>,
    pub palette: Option<Vec<[u8; 4]>>,
}

impl RwImageRecord {
    /// Creates a new image record without backing pixel memory until [`Self::allocate_pixels`] is called.
    pub fn new(va: u32, width: u32, height: u32, depth: u32) -> Self {
        let bytes_per_pixel = (depth.max(8) + 7) / 8;
        let stride = width.saturating_mul(bytes_per_pixel);
        Self {
            va,
            width,
            height,
            depth,
            stride,
            pixels: Vec::new(),
            palette: None,
        }
    }

    /// Allocates zero-initialized pixel memory for this image (and palette for 4/8-bit images).
    pub fn allocate_pixels(&mut self) {
        let total = (self.stride as usize).saturating_mul(self.height as usize);
        self.pixels = vec![0u8; total];
        if self.depth <= 8 {
            let entries = 1usize << self.depth.min(8);
            self.palette = Some(vec![[0u8; 4]; entries]);
        }
    }

    /// Releases pixel and palette buffers for this image.
    pub fn free_pixels(&mut self) {
        self.pixels.clear();
        self.palette = None;
    }

    /// Reads an RGBA/raw pixel slice at `(x, y)` if allocated and in bounds.
    pub fn pixel_at(&self, x: u32, y: u32) -> Option<&[u8]> {
        if x >= self.width || y >= self.height || self.pixels.is_empty() {
            return None;
        }
        let bpp = ((self.depth.max(8) + 7) / 8) as usize;
        let offset = (y as usize) * (self.stride as usize) + (x as usize) * bpp;
        self.pixels.get(offset..offset + bpp)
    }

    /// Writes a pixel slice at `(x, y)` if allocated and in bounds.
    pub fn set_pixel_at(&mut self, x: u32, y: u32, data: &[u8]) -> bool {
        if x >= self.width || y >= self.height || self.pixels.is_empty() {
            return false;
        }
        let bpp = ((self.depth.max(8) + 7) / 8) as usize;
        if data.len() != bpp {
            return false;
        }
        let offset = (y as usize) * (self.stride as usize) + (x as usize) * bpp;
        if let Some(dst) = self.pixels.get_mut(offset..offset + bpp) {
            dst.copy_from_slice(data);
            return true;
        }
        false
    }
}

/// Side-table tracking active [`RwImageRecord`] objects.
#[derive(Clone, Debug)]
pub struct RwImageState {
    images: HashMap<u32, RwImageRecord>,
    alloc_cursor: u32,
}

impl Default for RwImageState {
    fn default() -> Self {
        Self::new()
    }
}

impl RwImageState {
    /// Creates an empty [`RwImageState`].
    pub fn new() -> Self {
        Self {
            images: HashMap::new(),
            alloc_cursor: IMAGE_ALLOC_BASE,
        }
    }

    fn alloc_va(&mut self) -> u32 {
        let va = self.alloc_cursor;
        self.alloc_cursor = self.alloc_cursor.wrapping_add(IMAGE_ALLOC_STRIDE);
        va
    }

    /// Creates a new image record and returns its synthetic VA.
    pub fn create(&mut self, width: u32, height: u32, depth: u32) -> u32 {
        let va = self.alloc_va();
        self.images.insert(va, RwImageRecord::new(va, width, height, depth));
        va
    }

    /// Destroys an image record by VA.
    pub fn destroy(&mut self, va: u32) -> bool {
        self.images.remove(&va).is_some()
    }

    /// Returns an immutable reference to an image record.
    pub fn get(&self, va: u32) -> Option<&RwImageRecord> {
        self.images.get(&va)
    }

    /// Returns a mutable reference to an image record.
    pub fn get_mut(&mut self, va: u32) -> Option<&mut RwImageRecord> {
        self.images.get_mut(&va)
    }

    /// Returns the number of tracked images.
    pub fn len(&self) -> usize {
        self.images.len()
    }

    /// Returns `true` if no images are tracked.
    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }
}

/// Registers portable RenderWare `RwImage` shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<RwImageState>>) {
    // RwImageCreate(width, height, depth) -> RwImage*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwImageCreate",
        Arc::new(move |ctx, mem, _table| {
            let width = read_stack_arg(ctx, mem, 0)?;
            let height = read_stack_arg(ctx, mem, 1)?;
            let depth = read_stack_arg(ctx, mem, 2)?;
            let va = s.lock().expect("RwImageState mutex poisoned").create(width, height, depth);
            return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            Ok(())
        }),
    );

    // RwImageDestroy(image) -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwImageDestroy",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let ok = s.lock().expect("RwImageState mutex poisoned").destroy(va);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwImageAllocatePixels(image) -> RwImage*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwImageAllocatePixels",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let mut guard = s.lock().expect("RwImageState mutex poisoned");
            let ret = if let Some(img) = guard.get_mut(va) {
                img.allocate_pixels();
                va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwImageFreePixels(image) -> RwImage*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwImageFreePixels",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let mut guard = s.lock().expect("RwImageState mutex poisoned");
            let ret = if let Some(img) = guard.get_mut(va) {
                img.free_pixels();
                va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwImageGetWidth(image) -> RwInt32
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwImageGetWidth",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let w = s.lock().expect("RwImageState mutex poisoned").get(va).map_or(0, |i| i.width);
            return_with_abi(ctx, mem, Abi::Cdecl, w)?;
            Ok(())
        }),
    );

    // RwImageGetHeight(image) -> RwInt32
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwImageGetHeight",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let h = s.lock().expect("RwImageState mutex poisoned").get(va).map_or(0, |i| i.height);
            return_with_abi(ctx, mem, Abi::Cdecl, h)?;
            Ok(())
        }),
    );

    // RwImageGetDepth(image) -> RwInt32
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwImageGetDepth",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let d = s.lock().expect("RwImageState mutex poisoned").get(va).map_or(0, |i| i.depth);
            return_with_abi(ctx, mem, Abi::Cdecl, d)?;
            Ok(())
        }),
    );

    // RwImageGetStride(image) -> RwInt32
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwImageGetStride",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let stride = s.lock().expect("RwImageState mutex poisoned").get(va).map_or(0, |i| i.stride);
            return_with_abi(ctx, mem, Abi::Cdecl, stride)?;
            Ok(())
        }),
    );
}
