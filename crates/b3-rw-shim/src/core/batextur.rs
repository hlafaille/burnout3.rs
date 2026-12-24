//! Portable RenderWare 3.6 `RwTexture` and `RwTexDictionary` helpers (`batextur`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

/// Base synthetic guest VA for host-allocated `RwTexture` / `RwTexDictionary` handles.
pub const TEX_ALLOC_BASE: u32 = 0x0540_0000;
const TEX_ALLOC_STRIDE: u32 = 0x60;

/// Maximum RenderWare texture name length (excluding null terminator).
pub const RW_TEXTURE_NAME_LENGTH: usize = 32;

/// Reads a null-terminated C string from guest memory up to `max_len` bytes.
fn read_guest_cstr(mem: &GuestMemory, va: u32, max_len: usize) -> Result<String, MemFault> {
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

/// Host-side record for a RenderWare `RwTexture`.
#[derive(Clone, Debug)]
pub struct RwTextureRecord {
    pub va: u32,
    pub raster_va: u32,
    pub dict_va: u32,
    pub name: String,
    pub mask_name: String,
    pub filter_addressing: u32,
    pub ref_count: u32,
}

impl RwTextureRecord {
    /// Creates a new texture record referencing `raster_va`.
    pub fn new(va: u32, raster_va: u32) -> Self {
        Self {
            va,
            raster_va,
            dict_va: 0,
            name: String::new(),
            mask_name: String::new(),
            filter_addressing: 0,
            ref_count: 1,
        }
    }
}

/// Host-side record for a RenderWare `RwTexDictionary`.
#[derive(Clone, Debug, Default)]
pub struct RwTexDictionaryRecord {
    pub va: u32,
    pub textures: Vec<u32>,
}

/// Side-table tracking [`RwTextureRecord`] and [`RwTexDictionaryRecord`] instances.
#[derive(Clone, Debug)]
pub struct RwTextureState {
    textures: HashMap<u32, RwTextureRecord>,
    dicts: HashMap<u32, RwTexDictionaryRecord>,
    pub current_dict: u32,
    alloc_cursor: u32,
}

impl Default for RwTextureState {
    fn default() -> Self {
        Self::new()
    }
}

impl RwTextureState {
    /// Creates an empty [`RwTextureState`].
    pub fn new() -> Self {
        Self {
            textures: HashMap::new(),
            dicts: HashMap::new(),
            current_dict: 0,
            alloc_cursor: TEX_ALLOC_BASE,
        }
    }

    fn alloc_va(&mut self) -> u32 {
        let va = self.alloc_cursor;
        self.alloc_cursor = self.alloc_cursor.wrapping_add(TEX_ALLOC_STRIDE);
        va
    }

    /// Creates a new texture referencing `raster_va` and returns its synthetic VA.
    pub fn create_texture(&mut self, raster_va: u32) -> u32 {
        let va = self.alloc_va();
        self.textures.insert(va, RwTextureRecord::new(va, raster_va));
        va
    }

    /// Decrements a texture's reference count, destroying it when it reaches zero.
    pub fn destroy_texture(&mut self, tex_va: u32) -> bool {
        let should_remove = match self.textures.get_mut(&tex_va) {
            Some(tex) => {
                tex.ref_count = tex.ref_count.saturating_sub(1);
                tex.ref_count == 0
            }
            None => return false,
        };
        if should_remove {
            if let Some(tex) = self.textures.remove(&tex_va)
                && tex.dict_va != 0
                && let Some(dict) = self.dicts.get_mut(&tex.dict_va)
            {
                dict.textures.retain(|&t| t != tex_va);
            }
        }
        true
    }

    /// Creates a new empty texture dictionary and returns its synthetic VA.
    pub fn create_dict(&mut self) -> u32 {
        let va = self.alloc_va();
        self.dicts.insert(
            va,
            RwTexDictionaryRecord {
                va,
                textures: Vec::new(),
            },
        );
        va
    }

    /// Destroys a texture dictionary and clears `dict_va` on member textures.
    pub fn destroy_dict(&mut self, dict_va: u32) -> bool {
        let Some(dict) = self.dicts.remove(&dict_va) else {
            return false;
        };
        if self.current_dict == dict_va {
            self.current_dict = 0;
        }
        for tex_va in dict.textures {
            if let Some(tex) = self.textures.get_mut(&tex_va) {
                tex.dict_va = 0;
            }
        }
        true
    }

    /// Adds `tex_va` to `dict_va`, removing it from any previous dictionary.
    pub fn add_texture(&mut self, dict_va: u32, tex_va: u32) -> bool {
        if !self.dicts.contains_key(&dict_va) || !self.textures.contains_key(&tex_va) {
            return false;
        }
        let old_dict = self.textures.get(&tex_va).map(|t| t.dict_va).unwrap_or(0);
        if old_dict != 0 && old_dict != dict_va {
            if let Some(d) = self.dicts.get_mut(&old_dict) {
                d.textures.retain(|&t| t != tex_va);
            }
        }
        if let Some(tex) = self.textures.get_mut(&tex_va) {
            tex.dict_va = dict_va;
        }
        if let Some(dict) = self.dicts.get_mut(&dict_va)
            && !dict.textures.contains(&tex_va)
        {
            dict.textures.push(tex_va);
        }
        true
    }

    /// Removes `tex_va` from its owning dictionary.
    pub fn remove_texture(&mut self, tex_va: u32) -> bool {
        let Some(tex) = self.textures.get_mut(&tex_va) else {
            return false;
        };
        let dict_va = tex.dict_va;
        tex.dict_va = 0;
        if dict_va != 0
            && let Some(dict) = self.dicts.get_mut(&dict_va)
        {
            dict.textures.retain(|&t| t != tex_va);
        }
        true
    }

    /// Looks up a texture in `dict_va` by case-insensitive name match.
    pub fn find_named_texture(&self, dict_va: u32, name: &str) -> u32 {
        let Some(dict) = self.dicts.get(&dict_va) else {
            return 0;
        };
        for &tex_va in &dict.textures {
            if let Some(tex) = self.textures.get(&tex_va)
                && tex.name.eq_ignore_ascii_case(name)
            {
                return tex_va;
            }
        }
        0
    }

    /// Returns a snapshot of texture VAs in `dict_va`.
    pub fn dict_textures(&self, dict_va: u32) -> Vec<u32> {
        self.dicts
            .get(&dict_va)
            .map(|d| d.textures.clone())
            .unwrap_or_default()
    }

    /// Returns an immutable reference to a texture record.
    pub fn get_texture(&self, tex_va: u32) -> Option<&RwTextureRecord> {
        self.textures.get(&tex_va)
    }

    /// Returns a mutable reference to a texture record.
    pub fn get_texture_mut(&mut self, tex_va: u32) -> Option<&mut RwTextureRecord> {
        self.textures.get_mut(&tex_va)
    }
}

/// Registers portable RenderWare `RwTexture` and `RwTexDictionary` shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<RwTextureState>>) {
    // RwTextureCreate(raster) -> RwTexture*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTextureCreate",
        Arc::new(move |ctx, mem, _table| {
            let raster_va = read_stack_arg(ctx, mem, 0)?;
            let va = s.lock().expect("RwTextureState mutex poisoned").create_texture(raster_va);
            return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            Ok(())
        }),
    );

    // RwTextureDestroy(texture) -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTextureDestroy",
        Arc::new(move |ctx, mem, _table| {
            let tex_va = read_stack_arg(ctx, mem, 0)?;
            let ok = s.lock().expect("RwTextureState mutex poisoned").destroy_texture(tex_va);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwTextureSetName(texture, name*) -> RwTexture*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTextureSetName",
        Arc::new(move |ctx, mem, _table| {
            let tex_va = read_stack_arg(ctx, mem, 0)?;
            let name_va = read_stack_arg(ctx, mem, 1)?;
            let name = read_guest_cstr(mem, name_va, RW_TEXTURE_NAME_LENGTH)?;
            let mut guard = s.lock().expect("RwTextureState mutex poisoned");
            let ret = if let Some(tex) = guard.get_texture_mut(tex_va) {
                tex.name = name;
                tex_va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwTextureSetMaskName(texture, maskName*) -> RwTexture*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTextureSetMaskName",
        Arc::new(move |ctx, mem, _table| {
            let tex_va = read_stack_arg(ctx, mem, 0)?;
            let name_va = read_stack_arg(ctx, mem, 1)?;
            let mask_name = read_guest_cstr(mem, name_va, RW_TEXTURE_NAME_LENGTH)?;
            let mut guard = s.lock().expect("RwTextureState mutex poisoned");
            let ret = if let Some(tex) = guard.get_texture_mut(tex_va) {
                tex.mask_name = mask_name;
                tex_va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwTextureSetRaster(texture, raster) -> RwTexture*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTextureSetRaster",
        Arc::new(move |ctx, mem, _table| {
            let tex_va = read_stack_arg(ctx, mem, 0)?;
            let raster_va = read_stack_arg(ctx, mem, 1)?;
            let mut guard = s.lock().expect("RwTextureState mutex poisoned");
            let ret = if let Some(tex) = guard.get_texture_mut(tex_va) {
                tex.raster_va = raster_va;
                tex_va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwTextureGetRaster(texture) -> RwRaster*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTextureGetRaster",
        Arc::new(move |ctx, mem, _table| {
            let tex_va = read_stack_arg(ctx, mem, 0)?;
            let raster_va = s
                .lock()
                .expect("RwTextureState mutex poisoned")
                .get_texture(tex_va)
                .map_or(0, |t| t.raster_va);
            return_with_abi(ctx, mem, Abi::Cdecl, raster_va)?;
            Ok(())
        }),
    );

    // RwTexDictionaryCreate() -> RwTexDictionary*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTexDictionaryCreate",
        Arc::new(move |ctx, mem, _table| {
            let va = s.lock().expect("RwTextureState mutex poisoned").create_dict();
            return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            Ok(())
        }),
    );

    // RwTexDictionaryDestroy(dict) -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTexDictionaryDestroy",
        Arc::new(move |ctx, mem, _table| {
            let dict_va = read_stack_arg(ctx, mem, 0)?;
            let ok = s.lock().expect("RwTextureState mutex poisoned").destroy_dict(dict_va);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwTexDictionaryAddTexture(dict, texture) -> RwTexture*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTexDictionaryAddTexture",
        Arc::new(move |ctx, mem, _table| {
            let dict_va = read_stack_arg(ctx, mem, 0)?;
            let tex_va = read_stack_arg(ctx, mem, 1)?;
            let ok = s
                .lock()
                .expect("RwTextureState mutex poisoned")
                .add_texture(dict_va, tex_va);
            return_with_abi(ctx, mem, Abi::Cdecl, if ok { tex_va } else { 0 })?;
            Ok(())
        }),
    );

    // RwTexDictionaryRemoveTexture(texture) -> RwTexture*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTexDictionaryRemoveTexture",
        Arc::new(move |ctx, mem, _table| {
            let tex_va = read_stack_arg(ctx, mem, 0)?;
            let ok = s.lock().expect("RwTextureState mutex poisoned").remove_texture(tex_va);
            return_with_abi(ctx, mem, Abi::Cdecl, if ok { tex_va } else { 0 })?;
            Ok(())
        }),
    );

    // RwTexDictionaryFindNamedTexture(dict, name*) -> RwTexture*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTexDictionaryFindNamedTexture",
        Arc::new(move |ctx, mem, _table| {
            let dict_va = read_stack_arg(ctx, mem, 0)?;
            let name_va = read_stack_arg(ctx, mem, 1)?;
            let name = read_guest_cstr(mem, name_va, RW_TEXTURE_NAME_LENGTH)?;
            let found = s
                .lock()
                .expect("RwTextureState mutex poisoned")
                .find_named_texture(dict_va, &name);
            return_with_abi(ctx, mem, Abi::Cdecl, found)?;
            Ok(())
        }),
    );

    // RwTexDictionarySetCurrent(dict) -> RwTexDictionary*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTexDictionarySetCurrent",
        Arc::new(move |ctx, mem, _table| {
            let dict_va = read_stack_arg(ctx, mem, 0)?;
            s.lock().expect("RwTextureState mutex poisoned").current_dict = dict_va;
            return_with_abi(ctx, mem, Abi::Cdecl, dict_va)?;
            Ok(())
        }),
    );

    // RwTexDictionaryGetCurrent() -> RwTexDictionary*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwTexDictionaryGetCurrent",
        Arc::new(move |ctx, mem, _table| {
            let cur = s.lock().expect("RwTextureState mutex poisoned").current_dict;
            return_with_abi(ctx, mem, Abi::Cdecl, cur)?;
            Ok(())
        }),
    );

    // RwTexDictionaryForAllTextures(dict, callBack, data) -> dict
    table.register_native_symbol(
        "rw::core::RwTexDictionaryForAllTextures",
        Arc::new(move |ctx, mem, dispatch| {
            let dict_va = read_stack_arg(ctx, mem, 0)?;
            let cb_va = read_stack_arg(ctx, mem, 1)?;
            let data_va = read_stack_arg(ctx, mem, 2)?;
            let textures = state
                .lock()
                .expect("RwTextureState mutex poisoned")
                .dict_textures(dict_va);
            if cb_va != 0 {
                for tex_va in textures {
                    let cont = dispatch.call_guest(ctx, mem, Abi::Cdecl, cb_va, &[tex_va, data_va])?;
                    if cont == 0 {
                        break;
                    }
                }
            }
            return_with_abi(ctx, mem, Abi::Cdecl, dict_va)?;
            Ok(())
        }),
    );
}
