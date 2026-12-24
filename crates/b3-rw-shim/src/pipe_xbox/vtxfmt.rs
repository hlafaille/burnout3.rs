//! RenderWare 3.6 Immediate 3D vertex format and guest matrix helpers.

use b3_platform::gpu::{VertexAttribute, VertexFormat, VertexLayout};
use b3_runtime::{GuestMemory, MemFault};
use glam::Mat4;

/// Guest-RAM layout of a RenderWare 3.6 Xbox `RwIm3DVertex` (36 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RwIm3DVertexGuest {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub nx: f32,
    pub ny: f32,
    pub nz: f32,
    pub color: u32,
    pub u: f32,
    pub v: f32,
}

const _: () = assert!(std::mem::size_of::<RwIm3DVertexGuest>() == 36);

/// Size of a single guest `RwIm3DVertex` in bytes.
pub const RW_IM3D_VERTEX_SIZE: usize = 36;

/// Reads `count` contiguous `RwIm3DVertexGuest` structs from guest memory starting at `base_va`.
pub fn read_im3d_vertices(
    mem: &GuestMemory,
    base_va: u32,
    count: usize,
) -> Result<Vec<RwIm3DVertexGuest>, MemFault> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let offset = (i * RW_IM3D_VERTEX_SIZE) as u32;
        let va = base_va.wrapping_add(offset);
        out.push(RwIm3DVertexGuest {
            x: mem.read_f32(va)?,
            y: mem.read_f32(va.wrapping_add(0x04))?,
            z: mem.read_f32(va.wrapping_add(0x08))?,
            nx: mem.read_f32(va.wrapping_add(0x0C))?,
            ny: mem.read_f32(va.wrapping_add(0x10))?,
            nz: mem.read_f32(va.wrapping_add(0x14))?,
            color: mem.read_u32(va.wrapping_add(0x18))?,
            u: mem.read_f32(va.wrapping_add(0x1C))?,
            v: mem.read_f32(va.wrapping_add(0x20))?,
        });
    }
    Ok(out)
}

/// Writes `RwIm3DVertexGuest` structs back into guest memory starting at `base_va`.
pub fn write_im3d_vertices(
    mem: &GuestMemory,
    base_va: u32,
    verts: &[RwIm3DVertexGuest],
) -> Result<(), MemFault> {
    for (i, v) in verts.iter().enumerate() {
        let offset = (i * RW_IM3D_VERTEX_SIZE) as u32;
        let va = base_va.wrapping_add(offset);
        mem.write_f32(va, v.x)?;
        mem.write_f32(va.wrapping_add(0x04), v.y)?;
        mem.write_f32(va.wrapping_add(0x08), v.z)?;
        mem.write_f32(va.wrapping_add(0x0C), v.nx)?;
        mem.write_f32(va.wrapping_add(0x10), v.ny)?;
        mem.write_f32(va.wrapping_add(0x14), v.nz)?;
        mem.write_u32(va.wrapping_add(0x18), v.color)?;
        mem.write_f32(va.wrapping_add(0x1C), v.u)?;
        mem.write_f32(va.wrapping_add(0x20), v.v)?;
    }
    Ok(())
}

/// Reads a 64-byte RenderWare `RwMatrix` from guest memory at `va` into a column-major [`Mat4`].
///
/// Guest `RwMatrix` layout:
/// - `+0x00..+0x0C`: `right` (`x, y, z`), `+0x0C`: `flags` (skipped -> `0.0`)
/// - `+0x10..+0x1C`: `up`    (`x, y, z`), `+0x1C`: `pad1`  (skipped -> `0.0`)
/// - `+0x20..+0x2C`: `at`    (`x, y, z`), `+0x2C`: `pad2`  (skipped -> `0.0`)
/// - `+0x30..+0x3C`: `pos`   (`x, y, z`), `+0x3C`: `pad3`  (skipped -> `1.0`)
pub fn read_rw_matrix_as_mat4(mem: &GuestMemory, va: u32) -> Result<Mat4, MemFault> {
    let rx = mem.read_f32(va)?;
    let ry = mem.read_f32(va.wrapping_add(0x04))?;
    let rz = mem.read_f32(va.wrapping_add(0x08))?;

    let ux = mem.read_f32(va.wrapping_add(0x10))?;
    let uy = mem.read_f32(va.wrapping_add(0x14))?;
    let uz = mem.read_f32(va.wrapping_add(0x18))?;

    let ax = mem.read_f32(va.wrapping_add(0x20))?;
    let ay = mem.read_f32(va.wrapping_add(0x24))?;
    let az = mem.read_f32(va.wrapping_add(0x28))?;

    let px = mem.read_f32(va.wrapping_add(0x30))?;
    let py = mem.read_f32(va.wrapping_add(0x34))?;
    let pz = mem.read_f32(va.wrapping_add(0x38))?;

    Ok(Mat4::from_cols_array(&[
        rx, ry, rz, 0.0, // right
        ux, uy, uz, 0.0, // up
        ax, ay, az, 0.0, // at
        px, py, pz, 1.0, // pos
    ]))
}

/// Returns the GPU [`VertexLayout`] matching [`pack_im3d_vertex_bytes`] (36-byte stride).
pub fn im3d_vertex_layout() -> VertexLayout {
    VertexLayout {
        stride: RW_IM3D_VERTEX_SIZE as u32,
        attributes: vec![
            VertexAttribute {
                location: 0,
                offset: 0,
                format: VertexFormat::Float3,
            },
            VertexAttribute {
                location: 1,
                offset: 12,
                format: VertexFormat::Float3,
            },
            VertexAttribute {
                location: 2,
                offset: 24,
                format: VertexFormat::Unorm8x4,
            },
            VertexAttribute {
                location: 3,
                offset: 28,
                format: VertexFormat::Float2,
            },
        ],
    }
}

/// Packs [`RwIm3DVertexGuest`] entries into little-endian GPU vertex buffer bytes matching
/// [`im3d_vertex_layout`].
///
/// Guest `color` is Xbox ARGB (`0xAARRGGBB`) and is converted to RGBA byte order for
/// `VertexFormat::Unorm8x4`.
pub fn pack_im3d_vertex_bytes(verts: &[RwIm3DVertexGuest]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(verts.len() * RW_IM3D_VERTEX_SIZE);
    for v in verts {
        bytes.extend_from_slice(&v.x.to_le_bytes());
        bytes.extend_from_slice(&v.y.to_le_bytes());
        bytes.extend_from_slice(&v.z.to_le_bytes());
        bytes.extend_from_slice(&v.nx.to_le_bytes());
        bytes.extend_from_slice(&v.ny.to_le_bytes());
        bytes.extend_from_slice(&v.nz.to_le_bytes());
        let r = ((v.color >> 16) & 0xFF) as u8;
        let g = ((v.color >> 8) & 0xFF) as u8;
        let b = (v.color & 0xFF) as u8;
        let a = ((v.color >> 24) & 0xFF) as u8;
        bytes.extend_from_slice(&[r, g, b, a]);
        bytes.extend_from_slice(&v.u.to_le_bytes());
        bytes.extend_from_slice(&v.v.to_le_bytes());
    }
    bytes
}
