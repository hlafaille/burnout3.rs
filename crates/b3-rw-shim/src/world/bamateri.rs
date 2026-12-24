//! RenderWare 3.6 `RpMaterial` and `RpMatList` chunk parsers and guest shims.

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

use super::WorldState;

/// RenderWare binary stream chunk ID for raw struct payloads.
pub const RW_ID_STRUCT: u32 = 0x0001;
/// RenderWare binary stream chunk ID for ASCII string payloads.
pub const RW_ID_STRING: u32 = 0x0002;
/// RenderWare binary stream chunk ID for plugin extension blocks.
pub const RW_ID_EXTENSION: u32 = 0x0003;
/// RenderWare binary stream chunk ID for texture reference blocks.
pub const RW_ID_TEXTURE: u32 = 0x0006;
/// RenderWare binary stream chunk ID for `RpMaterial`.
pub const RW_ID_MATERIAL: u32 = 0x0007;
/// RenderWare binary stream chunk ID for `RpMatList`.
pub const RW_ID_MATLIST: u32 = 0x0008;

/// Size in bytes of a RenderWare binary stream chunk header.
pub const RW_CHUNK_HEADER_SIZE: usize = 12;

/// Header preceding every RenderWare 3.x binary stream chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RwChunkHeader {
    /// Chunk type identifier (`rwID_*`).
    pub chunk_type: u32,
    /// Size in bytes of the chunk payload excluding this 12-byte header.
    pub chunk_size: u32,
    /// RenderWare library version stamp.
    pub library_id: u32,
}

impl RwChunkHeader {
    /// Parses a 12-byte little-endian chunk header from the front of `data`.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < RW_CHUNK_HEADER_SIZE {
            return None;
        }
        Some(Self {
            chunk_type: u32::from_le_bytes(data[0..4].try_into().ok()?),
            chunk_size: u32::from_le_bytes(data[4..8].try_into().ok()?),
            library_id: u32::from_le_bytes(data[8..12].try_into().ok()?),
        })
    }

    /// Reads a 12-byte chunk header from guest memory at `va`.
    pub fn read_from_mem(mem: &GuestMemory, va: u32) -> Result<Option<Self>, MemFault> {
        let mut buf = [0u8; RW_CHUNK_HEADER_SIZE];
        mem.read_bytes(va, &mut buf)?;
        Ok(Self::parse(&buf))
    }

    /// Encodes this header as 12 little-endian bytes.
    pub fn to_bytes(self) -> [u8; RW_CHUNK_HEADER_SIZE] {
        let mut out = [0u8; RW_CHUNK_HEADER_SIZE];
        out[0..4].copy_from_slice(&self.chunk_type.to_le_bytes());
        out[4..8].copy_from_slice(&self.chunk_size.to_le_bytes());
        out[8..12].copy_from_slice(&self.library_id.to_le_bytes());
        out
    }
}

/// 8-bit RGBA color matching RenderWare `RwRGBA`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RwRgba {
    /// Red channel (`0..=255`).
    pub r: u8,
    /// Green channel (`0..=255`).
    pub g: u8,
    /// Blue channel (`0..=255`).
    pub b: u8,
    /// Alpha channel (`0..=255`).
    pub a: u8,
}

impl Default for RwRgba {
    fn default() -> Self {
        Self {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        }
    }
}

/// Material lighting coefficients matching RenderWare `RwSurfaceProperties`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RwSurfaceProperties {
    /// Ambient reflectance factor.
    pub ambient: f32,
    /// Specular reflectance factor.
    pub specular: f32,
    /// Diffuse reflectance factor.
    pub diffuse: f32,
}

impl Default for RwSurfaceProperties {
    fn default() -> Self {
        Self {
            ambient: 1.0,
            specular: 0.0,
            diffuse: 1.0,
        }
    }
}

/// Clean-room representation of a RenderWare `RpMaterial`.
#[derive(Clone, Debug, PartialEq)]
pub struct RpMaterial {
    /// Guest virtual address handle identifying this material.
    pub handle: u32,
    /// Material flags from stream data.
    pub flags: u32,
    /// Base RGBA color modulation.
    pub color: RwRgba,
    /// Surface lighting properties.
    pub surface_props: RwSurfaceProperties,
    /// Whether the material carries a texture chunk.
    pub is_textured: bool,
    /// Optional primary texture name decoded from a child `rwID_TEXTURE` chunk.
    pub texture_name: Option<String>,
    /// Reference count matching RenderWare ownership semantics.
    pub ref_count: u32,
}

impl RpMaterial {
    /// Creates a new default white material with `ref_count == 1`.
    pub fn new(handle: u32) -> Self {
        Self {
            handle,
            flags: 0,
            color: RwRgba::default(),
            surface_props: RwSurfaceProperties::default(),
            is_textured: false,
            texture_name: None,
            ref_count: 1,
        }
    }

    /// Parses an `RpMaterial` from a slice starting at the `rwID_MATERIAL` chunk header.
    pub fn from_stream_chunk(data: &[u8], handle: u32) -> Option<Self> {
        let header = RwChunkHeader::parse(data)?;
        if header.chunk_type != RW_ID_MATERIAL {
            return None;
        }
        let payload_end = RW_CHUNK_HEADER_SIZE.checked_add(header.chunk_size as usize)?;
        if data.len() < payload_end {
            return None;
        }

        let mut mat = Self::new(handle);
        let mut cursor = RW_CHUNK_HEADER_SIZE;
        while cursor + RW_CHUNK_HEADER_SIZE <= payload_end {
            let child = RwChunkHeader::parse(&data[cursor..])?;
            let child_start = cursor + RW_CHUNK_HEADER_SIZE;
            let child_end = child_start.checked_add(child.chunk_size as usize)?;
            if child_end > payload_end {
                break;
            }
            let child_data = &data[child_start..child_end];
            match child.chunk_type {
                RW_ID_STRUCT if child_data.len() >= 16 => {
                    mat.flags = u32::from_le_bytes(child_data[0..4].try_into().ok()?);
                    mat.color = RwRgba {
                        r: child_data[4],
                        g: child_data[5],
                        b: child_data[6],
                        a: child_data[7],
                    };
                    // offset 8..12 is unused in RW 3.x stream layout
                    mat.is_textured =
                        u32::from_le_bytes(child_data[12..16].try_into().ok()?) != 0;
                    if child_data.len() >= 28 {
                        mat.surface_props = RwSurfaceProperties {
                            ambient: f32::from_le_bytes(child_data[16..20].try_into().ok()?),
                            specular: f32::from_le_bytes(child_data[20..24].try_into().ok()?),
                            diffuse: f32::from_le_bytes(child_data[24..28].try_into().ok()?),
                        };
                    }
                }
                RW_ID_TEXTURE => {
                    mat.is_textured = true;
                    mat.texture_name = parse_first_string_chunk(child_data);
                }
                _ => {}
            }
            cursor = child_end;
        }

        Some(mat)
    }

    /// Writes a compact guest-visible material stub (`flags`, `rgba`, `ref_count`).
    pub fn write_guest_stub(&self, mem: &GuestMemory) -> Result<(), MemFault> {
        let mut buf = [0u8; 24];
        buf[0..4].copy_from_slice(&self.flags.to_le_bytes());
        buf[4] = self.color.r;
        buf[5] = self.color.g;
        buf[6] = self.color.b;
        buf[7] = self.color.a;
        buf[8..12].copy_from_slice(&self.ref_count.to_le_bytes());
        buf[12..16].copy_from_slice(&self.surface_props.ambient.to_le_bytes());
        buf[16..20].copy_from_slice(&self.surface_props.specular.to_le_bytes());
        buf[20..24].copy_from_slice(&self.surface_props.diffuse.to_le_bytes());
        mem.write_bytes(self.handle, &buf)
    }
}

/// Clean-room representation of a RenderWare `RpMatList`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RpMatList {
    /// Ordered list of materials belonging to a geometry or world sector.
    pub materials: Vec<RpMaterial>,
}

impl RpMatList {
    /// Parses an `RpMatList` starting at the `rwID_MATLIST` chunk header.
    pub fn from_stream_chunk(data: &[u8], next_handle: &mut impl FnMut() -> u32) -> Option<Self> {
        let header = RwChunkHeader::parse(data)?;
        if header.chunk_type != RW_ID_MATLIST {
            return None;
        }
        let payload_end = RW_CHUNK_HEADER_SIZE.checked_add(header.chunk_size as usize)?;
        if data.len() < payload_end {
            return None;
        }

        let mut list = Self::default();
        let mut cursor = RW_CHUNK_HEADER_SIZE;
        while cursor + RW_CHUNK_HEADER_SIZE <= payload_end {
            let child = RwChunkHeader::parse(&data[cursor..])?;
            let child_start = cursor + RW_CHUNK_HEADER_SIZE;
            let child_end = child_start.checked_add(child.chunk_size as usize)?;
            if child_end > payload_end {
                break;
            }
            if child.chunk_type == RW_ID_MATERIAL
                && let Some(mat) =
                    RpMaterial::from_stream_chunk(&data[cursor..child_end], next_handle())
            {
                list.materials.push(mat);
            }
            cursor = child_end;
        }
        Some(list)
    }
}

fn parse_first_string_chunk(data: &[u8]) -> Option<String> {
    let mut cursor = 0;
    while cursor + RW_CHUNK_HEADER_SIZE <= data.len() {
        let child = RwChunkHeader::parse(&data[cursor..])?;
        let start = cursor + RW_CHUNK_HEADER_SIZE;
        let end = start.checked_add(child.chunk_size as usize)?;
        if end > data.len() {
            break;
        }
        if child.chunk_type == RW_ID_STRING {
            let raw = &data[start..end];
            let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            return String::from_utf8(raw[..nul].to_vec()).ok();
        }
        cursor = end;
    }
    None
}

/// Registers `rw::world::RpMaterial*` and `rw::world::RpMatList*` shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<WorldState>>) {
    // RpMaterialCreate() -> material_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpMaterialCreate",
            Arc::new(move |cpu, mem, _dispatch| {
                let mat = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let handle = guard.alloc_handle(0x40);
                    let mat = RpMaterial::new(handle);
                    guard.materials.insert(handle, mat.clone());
                    mat
                };
                mat.write_guest_stub(mem)?;
                return_with_abi(cpu, mem, Abi::Cdecl, mat.handle)?;
                Ok(())
            }),
        );
    }

    // RpMaterialDestroy(material_va) -> bool
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpMaterialDestroy",
            Arc::new(move |cpu, mem, _dispatch| {
                let mat_va = read_stack_arg(cpu, mem, 0)?;
                let ok = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    if let Some(mat) = guard.materials.get_mut(&mat_va) {
                        mat.ref_count = mat.ref_count.saturating_sub(1);
                        if mat.ref_count == 0 {
                            guard.materials.remove(&mat_va);
                        }
                        1
                    } else {
                        0
                    }
                };
                return_with_abi(cpu, mem, Abi::Cdecl, ok)?;
                Ok(())
            }),
        );
    }

    // RpMaterialSetColor(material_va, rgba_va) -> material_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpMaterialSetColor",
            Arc::new(move |cpu, mem, _dispatch| {
                let mat_va = read_stack_arg(cpu, mem, 0)?;
                let rgba_va = read_stack_arg(cpu, mem, 1)?;
                if mat_va != 0 && rgba_va != 0 {
                    let mut rgba = [0u8; 4];
                    mem.read_bytes(rgba_va, &mut rgba)?;
                    let updated = {
                        let mut guard = state.lock().expect("WorldState mutex poisoned");
                        guard.materials.get_mut(&mat_va).map(|mat| {
                            mat.color = RwRgba {
                                r: rgba[0],
                                g: rgba[1],
                                b: rgba[2],
                                a: rgba[3],
                            };
                            mat.clone()
                        })
                    };
                    if let Some(mat) = updated {
                        mat.write_guest_stub(mem)?;
                    }
                }
                return_with_abi(cpu, mem, Abi::Cdecl, mat_va)?;
                Ok(())
            }),
        );
    }

    // RpMaterialGetColor(material_va) -> rgba_va
    {
        table.register_native_symbol(
            "rw::world::RpMaterialGetColor",
            Arc::new(move |cpu, mem, _dispatch| {
                let mat_va = read_stack_arg(cpu, mem, 0)?;
                let rgba_va = if mat_va != 0 { mat_va.wrapping_add(4) } else { 0 };
                return_with_abi(cpu, mem, Abi::Cdecl, rgba_va)?;
                Ok(())
            }),
        );
    }

    // RpMaterialAddRef(material_va) -> material_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpMaterialAddRef",
            Arc::new(move |cpu, mem, _dispatch| {
                let mat_va = read_stack_arg(cpu, mem, 0)?;
                let updated = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.materials.get_mut(&mat_va).map(|mat| {
                        mat.ref_count = mat.ref_count.saturating_add(1);
                        mat.clone()
                    })
                };
                if let Some(mat) = updated {
                    mat.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, mat_va)?;
                Ok(())
            }),
        );
    }

    // RpMaterialStreamRead(stream_va) -> material_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpMaterialStreamRead",
            Arc::new(move |cpu, mem, _dispatch| {
                let stream_va = read_stack_arg(cpu, mem, 0)?;
                let result = if let Some(header) = RwChunkHeader::read_from_mem(mem, stream_va)?
                    && header.chunk_type == RW_ID_MATERIAL
                {
                    let total = RW_CHUNK_HEADER_SIZE + header.chunk_size as usize;
                    let mut buf = vec![0u8; total];
                    mem.read_bytes(stream_va, &mut buf)?;
                    let created = {
                        let mut guard = state.lock().expect("WorldState mutex poisoned");
                        let handle = guard.alloc_handle(0x40);
                        let mat = RpMaterial::from_stream_chunk(&buf, handle);
                        if let Some(ref m) = mat {
                            guard.materials.insert(handle, m.clone());
                        }
                        mat
                    };
                    if let Some(mat) = created {
                        mat.write_guest_stub(mem)?;
                        mat.handle
                    } else {
                        0
                    }
                } else {
                    0
                };
                return_with_abi(cpu, mem, Abi::Cdecl, result)?;
                Ok(())
            }),
        );
    }

    // RpMatListInitialize(matlist_va) -> matlist_va
    table.register_native_symbol(
        "rw::world::RpMatListInitialize",
        Arc::new(move |cpu, mem, _dispatch| {
            let matlist_va = read_stack_arg(cpu, mem, 0)?;
            if matlist_va != 0 {
                mem.write_bytes(matlist_va, &[0u8; 12])?;
            }
            return_with_abi(cpu, mem, Abi::Cdecl, matlist_va)?;
            Ok(())
        }),
    );

    // RpMatListDeinitialize(matlist_va) -> matlist_va
    table.register_native_symbol(
        "rw::world::RpMatListDeinitialize",
        Arc::new(move |cpu, mem, _dispatch| {
            let matlist_va = read_stack_arg(cpu, mem, 0)?;
            if matlist_va != 0 {
                mem.write_bytes(matlist_va, &[0u8; 12])?;
            }
            return_with_abi(cpu, mem, Abi::Cdecl, matlist_va)?;
            Ok(())
        }),
    );
}
