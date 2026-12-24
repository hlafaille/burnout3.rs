//! RenderWare 3.6 `RpGeometry` creation, reference counting, and stream parser.

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

use super::WorldState;
use super::bamateri::{RW_CHUNK_HEADER_SIZE, RW_ID_MATLIST, RW_ID_STRUCT, RpMatList, RwChunkHeader};

/// RenderWare binary stream chunk ID for `RpGeometry`.
pub const RW_ID_GEOMETRY: u32 = 0x000F;
/// RenderWare binary stream chunk ID for `RpGeometryList`.
pub const RW_ID_GEOMETRYLIST: u32 = 0x001A;

/// Geometry format flag: triangle strips.
pub const RP_GEOMETRY_TRISTRIP: u32 = 0x0001;
/// Geometry format flag: vertex positions.
pub const RP_GEOMETRY_POSITIONS: u32 = 0x0002;
/// Geometry format flag: single UV channel.
pub const RP_GEOMETRY_TEXTURED: u32 = 0x0004;
/// Geometry format flag: prelit vertex colors.
pub const RP_GEOMETRY_PRELIT: u32 = 0x0008;
/// Geometry format flag: vertex normals.
pub const RP_GEOMETRY_NORMALS: u32 = 0x0010;
/// Geometry format flag: lit geometry.
pub const RP_GEOMETRY_LIGHT: u32 = 0x0020;
/// Geometry format flag: modulate material color.
pub const RP_GEOMETRY_MODULATEMATERIALCOLOR: u32 = 0x0040;
/// Geometry format flag: multiple UV channels.
pub const RP_GEOMETRY_TEXTURED2: u32 = 0x0080;
/// Geometry format flag: platform-native geometry payload.
pub const RP_GEOMETRY_NATIVE: u32 = 0x0100_0000;

/// Parsed header fields from a `rwID_GEOMETRY` `rwID_STRUCT` chunk.
#[derive(Clone, Debug, PartialEq)]
pub struct RpGeometryHeader {
    /// Bitmask of `RP_GEOMETRY_*` format flags.
    pub format: u32,
    /// Number of triangles in the geometry.
    pub num_triangles: u32,
    /// Number of vertices in the geometry.
    pub num_vertices: u32,
    /// Number of morph targets (usually 1).
    pub num_morph_targets: u32,
    /// Optional ambient surface property.
    pub ambient: f32,
    /// Optional specular surface property.
    pub specular: f32,
    /// Optional diffuse surface property.
    pub diffuse: f32,
}

impl RpGeometryHeader {
    /// Parses a geometry struct header from the `rwID_STRUCT` payload bytes.
    pub fn parse_struct_header(data: &[u8]) -> Option<Self> {
        if data.len() < 16 {
            return None;
        }
        let format = u32::from_le_bytes(data[0..4].try_into().ok()?);
        let num_triangles = u32::from_le_bytes(data[4..8].try_into().ok()?);
        let num_vertices = u32::from_le_bytes(data[8..12].try_into().ok()?);
        let num_morph_targets = u32::from_le_bytes(data[12..16].try_into().ok()?);
        let (ambient, specular, diffuse) = if data.len() >= 28 {
            (
                f32::from_le_bytes(data[16..20].try_into().ok()?),
                f32::from_le_bytes(data[20..24].try_into().ok()?),
                f32::from_le_bytes(data[24..28].try_into().ok()?),
            )
        } else {
            (1.0, 0.0, 1.0)
        };
        Some(Self {
            format,
            num_triangles,
            num_vertices,
            num_morph_targets,
            ambient,
            specular,
            diffuse,
        })
    }
}

/// Clean-room representation of a RenderWare `RpGeometry`.
#[derive(Clone, Debug, PartialEq)]
pub struct RpGeometry {
    /// Guest virtual address handle identifying this geometry.
    pub handle: u32,
    /// Parsed stream/creation header.
    pub header: RpGeometryHeader,
    /// Reference count matching `RpGeometryAddRef`/`RpGeometryDestroy`.
    pub ref_count: u32,
    /// Material list referenced by triangles in this geometry.
    pub mat_list: RpMatList,
}

impl RpGeometry {
    /// Creates a new geometry with `ref_count == 1`.
    pub fn new(handle: u32, num_vertices: u32, num_triangles: u32, format: u32) -> Self {
        Self {
            handle,
            header: RpGeometryHeader {
                format,
                num_triangles,
                num_vertices,
                num_morph_targets: 1,
                ambient: 1.0,
                specular: 0.0,
                diffuse: 1.0,
            },
            ref_count: 1,
            mat_list: RpMatList::default(),
        }
    }

    /// Increments the geometry reference count.
    pub fn add_ref(&mut self) {
        self.ref_count = self.ref_count.saturating_add(1);
    }

    /// Decrements the geometry reference count and returns `true` if it reached 0.
    pub fn release(&mut self) -> bool {
        self.ref_count = self.ref_count.saturating_sub(1);
        self.ref_count == 0
    }

    /// Parses an `RpGeometry` starting at the `rwID_GEOMETRY` chunk header.
    pub fn from_stream_chunk(
        data: &[u8],
        handle: u32,
        next_mat_handle: &mut impl FnMut() -> u32,
    ) -> Option<Self> {
        let header = RwChunkHeader::parse(data)?;
        if header.chunk_type != RW_ID_GEOMETRY {
            return None;
        }
        let payload_end = RW_CHUNK_HEADER_SIZE.checked_add(header.chunk_size as usize)?;
        if data.len() < payload_end {
            return None;
        }

        let mut geom_header: Option<RpGeometryHeader> = None;
        let mut mat_list = RpMatList::default();
        let mut cursor = RW_CHUNK_HEADER_SIZE;

        while cursor + RW_CHUNK_HEADER_SIZE <= payload_end {
            let child = RwChunkHeader::parse(&data[cursor..])?;
            let child_start = cursor + RW_CHUNK_HEADER_SIZE;
            let child_end = child_start.checked_add(child.chunk_size as usize)?;
            if child_end > payload_end {
                break;
            }
            match child.chunk_type {
                RW_ID_STRUCT if geom_header.is_none() => {
                    geom_header = RpGeometryHeader::parse_struct_header(&data[child_start..child_end]);
                }
                RW_ID_MATLIST => {
                    if let Some(parsed) =
                        RpMatList::from_stream_chunk(&data[cursor..child_end], next_mat_handle)
                    {
                        mat_list = parsed;
                    }
                }
                _ => {}
            }
            cursor = child_end;
        }

        Some(Self {
            handle,
            header: geom_header?,
            ref_count: 1,
            mat_list,
        })
    }

    /// Writes a compact guest-visible geometry stub.
    pub fn write_guest_stub(&self, mem: &GuestMemory) -> Result<(), MemFault> {
        let mut buf = [0u8; 24];
        buf[0..4].copy_from_slice(&self.header.format.to_le_bytes());
        buf[4..8].copy_from_slice(&self.header.num_triangles.to_le_bytes());
        buf[8..12].copy_from_slice(&self.header.num_vertices.to_le_bytes());
        buf[12..16].copy_from_slice(&self.header.num_morph_targets.to_le_bytes());
        buf[16..20].copy_from_slice(&self.ref_count.to_le_bytes());
        buf[20..24].copy_from_slice(&(self.mat_list.materials.len() as u32).to_le_bytes());
        mem.write_bytes(self.handle, &buf)
    }
}

/// Registers `rw::world::RpGeometry*` shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<WorldState>>) {
    // RpGeometryCreate(num_verts, num_tris, format) -> geom_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpGeometryCreate",
            Arc::new(move |cpu, mem, _dispatch| {
                let num_verts = read_stack_arg(cpu, mem, 0)?;
                let num_tris = read_stack_arg(cpu, mem, 1)?;
                let format = read_stack_arg(cpu, mem, 2)?;
                let geom = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let handle = guard.alloc_handle(0x40);
                    let geom = RpGeometry::new(handle, num_verts, num_tris, format);
                    guard.geometries.insert(handle, geom.clone());
                    geom
                };
                geom.write_guest_stub(mem)?;
                return_with_abi(cpu, mem, Abi::Cdecl, geom.handle)?;
                Ok(())
            }),
        );
    }

    // RpGeometryDestroy(geom_va) -> bool
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpGeometryDestroy",
            Arc::new(move |cpu, mem, _dispatch| {
                let geom_va = read_stack_arg(cpu, mem, 0)?;
                let ok = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    if let Some(geom) = guard.geometries.get_mut(&geom_va) {
                        let should_remove = geom.release();
                        if should_remove {
                            guard.geometries.remove(&geom_va);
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

    // RpGeometryAddRef(geom_va) -> geom_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpGeometryAddRef",
            Arc::new(move |cpu, mem, _dispatch| {
                let geom_va = read_stack_arg(cpu, mem, 0)?;
                let updated = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.geometries.get_mut(&geom_va).map(|g| {
                        g.add_ref();
                        g.clone()
                    })
                };
                if let Some(geom) = updated {
                    geom.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, geom_va)?;
                Ok(())
            }),
        );
    }

    // RpGeometryLock(geom_va, lock_mode) -> geom_va
    table.register_native_symbol(
        "rw::world::RpGeometryLock",
        Arc::new(move |cpu, mem, _dispatch| {
            let geom_va = read_stack_arg(cpu, mem, 0)?;
            return_with_abi(cpu, mem, Abi::Cdecl, geom_va)?;
            Ok(())
        }),
    );

    // RpGeometryUnlock(geom_va) -> geom_va
    table.register_native_symbol(
        "rw::world::RpGeometryUnlock",
        Arc::new(move |cpu, mem, _dispatch| {
            let geom_va = read_stack_arg(cpu, mem, 0)?;
            return_with_abi(cpu, mem, Abi::Cdecl, geom_va)?;
            Ok(())
        }),
    );

    // RpGeometryGetNumVertices(geom_va) -> u32
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpGeometryGetNumVertices",
            Arc::new(move |cpu, mem, _dispatch| {
                let geom_va = read_stack_arg(cpu, mem, 0)?;
                let count = {
                    let guard = state.lock().expect("WorldState mutex poisoned");
                    guard
                        .geometries
                        .get(&geom_va)
                        .map(|g| g.header.num_vertices)
                        .unwrap_or(0)
                };
                return_with_abi(cpu, mem, Abi::Cdecl, count)?;
                Ok(())
            }),
        );
    }

    // RpGeometryGetNumTriangles(geom_va) -> u32
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpGeometryGetNumTriangles",
            Arc::new(move |cpu, mem, _dispatch| {
                let geom_va = read_stack_arg(cpu, mem, 0)?;
                let count = {
                    let guard = state.lock().expect("WorldState mutex poisoned");
                    guard
                        .geometries
                        .get(&geom_va)
                        .map(|g| g.header.num_triangles)
                        .unwrap_or(0)
                };
                return_with_abi(cpu, mem, Abi::Cdecl, count)?;
                Ok(())
            }),
        );
    }

    // RpGeometryStreamRead(stream_va) -> geom_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpGeometryStreamRead",
            Arc::new(move |cpu, mem, _dispatch| {
                let stream_va = read_stack_arg(cpu, mem, 0)?;
                let result = if let Some(header) = RwChunkHeader::read_from_mem(mem, stream_va)?
                    && header.chunk_type == RW_ID_GEOMETRY
                {
                    let total = RW_CHUNK_HEADER_SIZE + header.chunk_size as usize;
                    let mut buf = vec![0u8; total];
                    mem.read_bytes(stream_va, &mut buf)?;
                    let created = {
                        let mut guard = state.lock().expect("WorldState mutex poisoned");
                        let handle = guard.alloc_handle(0x40);
                        let mut mat_handles = Vec::new();
                        let geom = RpGeometry::from_stream_chunk(&buf, handle, &mut || {
                            let h = guard.alloc_handle(0x40);
                            mat_handles.push(h);
                            h
                        });
                        if let Some(ref g) = geom {
                            for m in &g.mat_list.materials {
                                guard.materials.insert(m.handle, m.clone());
                            }
                            guard.geometries.insert(handle, g.clone());
                        }
                        geom
                    };
                    if let Some(geom) = created {
                        for m in &geom.mat_list.materials {
                            m.write_guest_stub(mem)?;
                        }
                        geom.write_guest_stub(mem)?;
                        geom.handle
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
}
