//! RenderWare 3.6 Xbox native world sector stream deserialization (`b3_rw_shim::pipe_xbox`).

use b3_gpu_bridge::encoder::XboxPrimitiveType;

/// RenderWare platform identifier for Xbox native streams.
pub const RW_PLATFORM_XBOX: u32 = 5;

/// Packed byte size of a single [`WorldSectorVertex`] in the native stream format.
pub const WORLD_SECTOR_VERTEX_SIZE: usize = 44;

/// Size of the native world sector stream header in bytes (`platform_id`, `mesh_count`, `flags`).
const HEADER_SIZE: usize = 12;

/// Fixed byte size of each mesh header in the native world sector stream.
const MESH_HEADER_SIZE: usize = 24;

/// Dual-UV vertex format used by RenderWare 3.6 Xbox world sectors.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WorldSectorVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    /// Packed Xbox ARGB vertex color (`0xAARRGGBB`).
    pub color: u32,
    pub uv0: [f32; 2],
    pub uv1: [f32; 2],
}

const _: () = assert!(std::mem::size_of::<WorldSectorVertex>() == WORLD_SECTOR_VERTEX_SIZE);

/// Parsed mesh sub-section within a native Xbox world sector stream.
#[derive(Clone, Debug, PartialEq)]
pub struct NativeWorldMesh {
    pub material_index: u32,
    pub texture_va: u32,
    pub lightmap_va: u32,
    pub prim_type: XboxPrimitiveType,
    pub vertices: Vec<WorldSectorVertex>,
    pub indices: Vec<u16>,
}

fn prim_type_to_u32(prim: XboxPrimitiveType) -> u32 {
    match prim {
        XboxPrimitiveType::PointList => 0,
        XboxPrimitiveType::LineList => 1,
        XboxPrimitiveType::LineLoop => 2,
        XboxPrimitiveType::LineStrip => 3,
        XboxPrimitiveType::TriangleList => 4,
        XboxPrimitiveType::TriangleStrip => 5,
        XboxPrimitiveType::TriangleFan => 6,
        XboxPrimitiveType::QuadList => 7,
        XboxPrimitiveType::QuadStrip => 8,
    }
}

fn prim_type_from_u32(value: u32) -> Result<XboxPrimitiveType, String> {
    match value {
        0 => Ok(XboxPrimitiveType::PointList),
        1 => Ok(XboxPrimitiveType::LineList),
        2 => Ok(XboxPrimitiveType::LineLoop),
        3 => Ok(XboxPrimitiveType::LineStrip),
        4 => Ok(XboxPrimitiveType::TriangleList),
        5 => Ok(XboxPrimitiveType::TriangleStrip),
        6 => Ok(XboxPrimitiveType::TriangleFan),
        7 => Ok(XboxPrimitiveType::QuadList),
        8 => Ok(XboxPrimitiveType::QuadStrip),
        other => Err(format!("unknown XboxPrimitiveType tag: {other}")),
    }
}

struct ByteCursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or_else(|| "native world sector offset overflow".to_string())?;
        if end > self.bytes.len() {
            return Err(format!(
                "truncated native world sector stream: need {len} bytes at offset {}, have {}",
                self.offset,
                self.remaining()
            ));
        }
        let slice = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(slice)
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let raw = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([raw[0], raw[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let raw = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
    }

    fn read_f32(&mut self) -> Result<f32, String> {
        let raw = self.read_bytes(4)?;
        Ok(f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
    }
}

/// Parses a little-endian RenderWare 3.6 Xbox native world sector stream into [`NativeWorldMesh`]
/// entries.
///
/// Stream layout:
/// - Header (12 bytes): `platform_id: u32` (`RW_PLATFORM_XBOX`), `mesh_count: u32`, `flags: u32`
/// - Repeated `mesh_count` times:
///   - `material_index: u32`, `texture_va: u32`, `lightmap_va: u32`, `prim_type: u32`,
///     `vertex_count: u32`, `index_count: u32`
///   - `vertex_count` × 44-byte [`WorldSectorVertex`] records
///   - `index_count` × `u16` indices
pub fn parse_native_world_sector(bytes: &[u8]) -> Result<Vec<NativeWorldMesh>, String> {
    if bytes.len() < HEADER_SIZE {
        return Err(format!(
            "native world sector stream too short: {} bytes (need at least {HEADER_SIZE})",
            bytes.len()
        ));
    }

    let mut cur = ByteCursor::new(bytes);
    let platform_id = cur.read_u32()?;
    if platform_id != RW_PLATFORM_XBOX {
        return Err(format!(
            "unsupported native world sector platform id: {platform_id} (expected {RW_PLATFORM_XBOX})"
        ));
    }

    let mesh_count = cur.read_u32()? as usize;
    let _flags = cur.read_u32()?;

    let min_meshes_bytes = mesh_count
        .checked_mul(MESH_HEADER_SIZE)
        .ok_or_else(|| "mesh_count overflow in native world sector header".to_string())?;
    if min_meshes_bytes > cur.remaining() {
        return Err(format!(
            "truncated native world sector stream: {mesh_count} meshes require at least {min_meshes_bytes} bytes, have {}",
            cur.remaining()
        ));
    }

    let mut meshes = Vec::with_capacity(mesh_count);
    for mesh_idx in 0..mesh_count {
        let material_index = cur.read_u32()?;
        let texture_va = cur.read_u32()?;
        let lightmap_va = cur.read_u32()?;
        let prim_type = prim_type_from_u32(cur.read_u32()?)?;
        let vertex_count = cur.read_u32()? as usize;
        let index_count = cur.read_u32()? as usize;

        let vert_bytes = vertex_count
            .checked_mul(WORLD_SECTOR_VERTEX_SIZE)
            .ok_or_else(|| format!("vertex_count overflow in mesh {mesh_idx}"))?;
        let idx_bytes = index_count
            .checked_mul(2)
            .ok_or_else(|| format!("index_count overflow in mesh {mesh_idx}"))?;
        let mesh_payload_bytes = vert_bytes
            .checked_add(idx_bytes)
            .ok_or_else(|| format!("payload size overflow in mesh {mesh_idx}"))?;
        if mesh_payload_bytes > cur.remaining() {
            return Err(format!(
                "truncated mesh {mesh_idx} payload: need {mesh_payload_bytes} bytes, have {}",
                cur.remaining()
            ));
        }

        let mut vertices = Vec::with_capacity(vertex_count);
        for _ in 0..vertex_count {
            let pos = [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?];
            let normal = [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?];
            let color = cur.read_u32()?;
            let uv0 = [cur.read_f32()?, cur.read_f32()?];
            let uv1 = [cur.read_f32()?, cur.read_f32()?];
            vertices.push(WorldSectorVertex {
                pos,
                normal,
                color,
                uv0,
                uv1,
            });
        }

        let mut indices = Vec::with_capacity(index_count);
        for idx_pos in 0..index_count {
            let idx = cur.read_u16()?;
            if vertex_count == 0 || usize::from(idx) >= vertex_count {
                return Err(format!(
                    "mesh {mesh_idx} index[{idx_pos}] = {idx} out of bounds for {vertex_count} vertices"
                ));
            }
            indices.push(idx);
        }

        meshes.push(NativeWorldMesh {
            material_index,
            texture_va,
            lightmap_va,
            prim_type,
            vertices,
            indices,
        });
    }

    Ok(meshes)
}

/// Serializes `meshes` into the native RenderWare 3.6 Xbox world sector stream format consumed by
/// [`parse_native_world_sector`].
pub fn build_native_world_sector_bytes(meshes: &[NativeWorldMesh]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_SIZE + meshes.len() * MESH_HEADER_SIZE);
    out.extend_from_slice(&RW_PLATFORM_XBOX.to_le_bytes());
    out.extend_from_slice(&(meshes.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved flags

    for mesh in meshes {
        out.extend_from_slice(&mesh.material_index.to_le_bytes());
        out.extend_from_slice(&mesh.texture_va.to_le_bytes());
        out.extend_from_slice(&mesh.lightmap_va.to_le_bytes());
        out.extend_from_slice(&prim_type_to_u32(mesh.prim_type).to_le_bytes());
        out.extend_from_slice(&(mesh.vertices.len() as u32).to_le_bytes());
        out.extend_from_slice(&(mesh.indices.len() as u32).to_le_bytes());

        for v in &mesh.vertices {
            for f in v.pos {
                out.extend_from_slice(&f.to_le_bytes());
            }
            for f in v.normal {
                out.extend_from_slice(&f.to_le_bytes());
            }
            out.extend_from_slice(&v.color.to_le_bytes());
            for f in v.uv0 {
                out.extend_from_slice(&f.to_le_bytes());
            }
            for f in v.uv1 {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }

        for idx in &mesh.indices {
            out.extend_from_slice(&idx.to_le_bytes());
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_world_sector_round_trips() {
        let meshes = vec![NativeWorldMesh {
            material_index: 3,
            texture_va: 0x0040_1000,
            lightmap_va: 0x0040_2000,
            prim_type: XboxPrimitiveType::TriangleStrip,
            vertices: vec![
                WorldSectorVertex {
                    pos: [1.0, 2.0, 3.0],
                    normal: [0.0, 1.0, 0.0],
                    color: 0x80AA_BBCC,
                    uv0: [0.0, 1.0],
                    uv1: [0.25, 0.75],
                },
                WorldSectorVertex {
                    pos: [4.0, 5.0, 6.0],
                    normal: [0.0, 0.0, 1.0],
                    color: 0xFFFF_FFFF,
                    uv0: [1.0, 0.0],
                    uv1: [0.5, 0.5],
                },
                WorldSectorVertex {
                    pos: [7.0, 8.0, 9.0],
                    normal: [1.0, 0.0, 0.0],
                    color: 0xFF11_2233,
                    uv0: [0.5, 0.5],
                    uv1: [0.75, 0.25],
                },
            ],
            indices: vec![0, 1, 2],
        }];

        let bytes = build_native_world_sector_bytes(&meshes);
        let parsed = parse_native_world_sector(&bytes).expect("round-trip parse should succeed");
        assert_eq!(parsed, meshes);
    }

    #[test]
    fn native_world_sector_rejects_invalid_platform_and_truncation() {
        let mut bad_platform = vec![0u8; HEADER_SIZE];
        bad_platform[0..4].copy_from_slice(&99u32.to_le_bytes());
        assert!(parse_native_world_sector(&bad_platform).is_err());

        assert!(parse_native_world_sector(&[0u8; 4]).is_err());

        let valid = build_native_world_sector_bytes(&[NativeWorldMesh {
            material_index: 0,
            texture_va: 0,
            lightmap_va: 0,
            prim_type: XboxPrimitiveType::TriangleList,
            vertices: vec![WorldSectorVertex::default()],
            indices: vec![0],
        }]);
        assert!(parse_native_world_sector(&valid[..valid.len() - 1]).is_err());
    }

    #[test]
    fn native_world_sector_rejects_out_of_bounds_index() {
        let bytes = build_native_world_sector_bytes(&[NativeWorldMesh {
            material_index: 0,
            texture_va: 0,
            lightmap_va: 0,
            prim_type: XboxPrimitiveType::TriangleList,
            vertices: vec![WorldSectorVertex::default()],
            indices: vec![5],
        }]);
        assert!(parse_native_world_sector(&bytes).is_err());
    }
}
