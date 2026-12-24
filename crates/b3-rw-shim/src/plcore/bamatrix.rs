//! RenderWare 3.6 `plcore` 4x3 affine matrix layout and math shims (`bamatrix`).

use std::sync::Arc;

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};
use glam::{Affine3A, Mat3, Vec3};

use super::bavector::{RwV3d, read_rw_v3d};

/// Matrix orthogonality flag (`rwMATRIXTYPEORTHOGONAL`).
pub const RW_MATRIX_TYPE_ORTHOGONAL: u32 = 0x0000_0001;

/// Matrix unit-length/normal flag (`rwMATRIXTYPENORMAL`).
pub const RW_MATRIX_TYPE_NORMAL: u32 = 0x0000_0002;

/// Mask covering matrix type bits (`rwMATRIXTYPEMASK`).
pub const RW_MATRIX_TYPE_MASK: u32 = 0x0000_0003;

/// Matrix identity hint flag (`rwMATRIXINTERNALIDENTITY`).
pub const RW_MATRIX_TYPE_IDENTITY: u32 = 0x0002_0000;

/// Replace destination matrix with the operand (`rwCOMBINEREPLACE`).
pub const RW_COMBINE_REPLACE: u32 = 0;

/// Pre-concatenate operand before destination (`rwCOMBINEPRECONCAT`).
pub const RW_COMBINE_PRECONCAT: u32 = 1;

/// Post-concatenate operand after destination (`rwCOMBINEPOSTCONCAT`).
pub const RW_COMBINE_POSTCONCAT: u32 = 2;

/// Exact RW36 `RwMatrix` guest layout (64 bytes).
///
/// `flags` resides at offset `0x0C` and **must never** be overwritten with a
/// homogeneous `W` component (`0.0` / `1.0`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RwMatrix {
    pub right: RwV3d, // +0x00
    pub flags: u32,   // +0x0C
    pub up: RwV3d,    // +0x10
    pub pad1: u32,    // +0x1C
    pub at: RwV3d,    // +0x20
    pub pad2: u32,    // +0x2C
    pub pos: RwV3d,   // +0x30
    pub pad3: u32,    // +0x3C
}

const _: () = assert!(std::mem::size_of::<RwMatrix>() == 64);
const _: () = assert!(std::mem::offset_of!(RwMatrix, right) == 0x00);
const _: () = assert!(std::mem::offset_of!(RwMatrix, flags) == 0x0C);
const _: () = assert!(std::mem::offset_of!(RwMatrix, up) == 0x10);
const _: () = assert!(std::mem::offset_of!(RwMatrix, pad1) == 0x1C);
const _: () = assert!(std::mem::offset_of!(RwMatrix, at) == 0x20);
const _: () = assert!(std::mem::offset_of!(RwMatrix, pad2) == 0x2C);
const _: () = assert!(std::mem::offset_of!(RwMatrix, pos) == 0x30);
const _: () = assert!(std::mem::offset_of!(RwMatrix, pad3) == 0x3C);

impl RwMatrix {
    /// Returns an identity `RwMatrix` with orthonormal and identity flags set.
    #[inline]
    pub const fn identity() -> Self {
        Self {
            right: RwV3d::new(1.0, 0.0, 0.0),
            flags: RW_MATRIX_TYPE_ORTHOGONAL | RW_MATRIX_TYPE_NORMAL | RW_MATRIX_TYPE_IDENTITY,
            up: RwV3d::new(0.0, 1.0, 0.0),
            pad1: 0,
            at: RwV3d::new(0.0, 0.0, 1.0),
            pad2: 0,
            pos: RwV3d::new(0.0, 0.0, 0.0),
            pad3: 0,
        }
    }

    /// Converts the 3x3 linear basis (`right`, `up`, `at`) into a [`glam::Mat3`].
    #[inline]
    pub fn to_mat3(&self) -> Mat3 {
        Mat3::from_cols(
            self.right.to_vec3(),
            self.up.to_vec3(),
            self.at.to_vec3(),
        )
    }

    /// Converts the 4x3 affine transform into a [`glam::Affine3A`].
    ///
    /// Matches RW36 row-vector semantics:
    /// `p' = p.x * right + p.y * up + p.z * at + pos`.
    #[inline]
    pub fn to_affine3a(&self) -> Affine3A {
        Affine3A::from_cols(
            self.right.to_vec3().into(),
            self.up.to_vec3().into(),
            self.at.to_vec3().into(),
            self.pos.to_vec3().into(),
        )
    }

    /// Updates `right`, `up`, `at`, and `pos` from `affine` while preserving
    /// non-type upper flag bits (e.g. caller tag bits) and updating `RW_MATRIX_TYPE_MASK`.
    #[inline]
    pub fn set_from_affine3a(&mut self, affine: Affine3A, new_type_flags: u32) {
        self.right = RwV3d::from_vec3(Vec3::from(affine.matrix3.x_axis));
        self.up = RwV3d::from_vec3(Vec3::from(affine.matrix3.y_axis));
        self.at = RwV3d::from_vec3(Vec3::from(affine.matrix3.z_axis));
        self.pos = RwV3d::from_vec3(Vec3::from(affine.translation));
        self.flags = (self.flags & !RW_MATRIX_TYPE_MASK & !RW_MATRIX_TYPE_IDENTITY) | new_type_flags;
    }
}

/// Reads a 64-byte [`RwMatrix`] from guest memory at `va`, preserving `flags` and padding words.
pub fn read_rw_matrix(mem: &GuestMemory, va: u32) -> Result<RwMatrix, MemFault> {
    Ok(RwMatrix {
        right: read_rw_v3d(mem, va)?,
        flags: mem.read_u32(va.wrapping_add(0x0C))?,
        up: read_rw_v3d(mem, va.wrapping_add(0x10))?,
        pad1: mem.read_u32(va.wrapping_add(0x1C))?,
        at: read_rw_v3d(mem, va.wrapping_add(0x20))?,
        pad2: mem.read_u32(va.wrapping_add(0x2C))?,
        pos: read_rw_v3d(mem, va.wrapping_add(0x30))?,
        pad3: mem.read_u32(va.wrapping_add(0x3C))?,
    })
}

/// Writes a 64-byte [`RwMatrix`] to guest memory at `va`, preserving `flags` at `+0x0C`.
pub fn write_rw_matrix(mem: &GuestMemory, va: u32, m: &RwMatrix) -> Result<(), MemFault> {
    mem.write_f32(va, m.right.x)?;
    mem.write_f32(va.wrapping_add(0x04), m.right.y)?;
    mem.write_f32(va.wrapping_add(0x08), m.right.z)?;
    mem.write_u32(va.wrapping_add(0x0C), m.flags)?;

    mem.write_f32(va.wrapping_add(0x10), m.up.x)?;
    mem.write_f32(va.wrapping_add(0x14), m.up.y)?;
    mem.write_f32(va.wrapping_add(0x18), m.up.z)?;
    mem.write_u32(va.wrapping_add(0x1C), m.pad1)?;

    mem.write_f32(va.wrapping_add(0x20), m.at.x)?;
    mem.write_f32(va.wrapping_add(0x24), m.at.y)?;
    mem.write_f32(va.wrapping_add(0x28), m.at.z)?;
    mem.write_u32(va.wrapping_add(0x2C), m.pad2)?;

    mem.write_f32(va.wrapping_add(0x30), m.pos.x)?;
    mem.write_f32(va.wrapping_add(0x34), m.pos.y)?;
    mem.write_f32(va.wrapping_add(0x38), m.pos.z)?;
    mem.write_u32(va.wrapping_add(0x3C), m.pad3)
}

#[inline]
fn combine_affine(dst: Affine3A, op: Affine3A, combine_op: u32) -> Affine3A {
    match combine_op {
        RW_COMBINE_PRECONCAT => dst * op,
        RW_COMBINE_POSTCONCAT => op * dst,
        _ => op,
    }
}

/// Multiplies `mat_left` and `mat_right` in RW36 row-vector order:
/// `v * out = (v * mat_left) * mat_right`.
pub fn rw_matrix_multiply(mat_left: &RwMatrix, mat_right: &RwMatrix) -> RwMatrix {
    let affine = mat_right.to_affine3a() * mat_left.to_affine3a();
    let type_flags = (mat_left.flags & mat_right.flags) & RW_MATRIX_TYPE_MASK;
    let id_flag = if (mat_left.flags & mat_right.flags & RW_MATRIX_TYPE_IDENTITY) != 0 {
        RW_MATRIX_TYPE_IDENTITY
    } else {
        0
    };
    let mut out = RwMatrix::identity();
    out.flags = type_flags | id_flag;
    out.set_from_affine3a(affine, type_flags | id_flag);
    out
}

/// Applies a rotation around `axis` by `angle_deg` degrees to `matrix`.
pub fn rw_matrix_rotate(matrix: &mut RwMatrix, axis: RwV3d, angle_deg: f32, combine_op: u32) {
    let axis_vec = axis.to_vec3().normalize_or_zero();
    let rot = if axis_vec == Vec3::ZERO {
        Affine3A::IDENTITY
    } else {
        Affine3A::from_axis_angle(axis_vec, angle_deg.to_radians())
    };
    let next = combine_affine(matrix.to_affine3a(), rot, combine_op);
    let flags = match combine_op {
        RW_COMBINE_REPLACE => RW_MATRIX_TYPE_ORTHOGONAL | RW_MATRIX_TYPE_NORMAL,
        _ => matrix.flags & RW_MATRIX_TYPE_MASK,
    };
    matrix.set_from_affine3a(next, flags);
}

/// Applies a translation by `translation` to `matrix`.
pub fn rw_matrix_translate(matrix: &mut RwMatrix, translation: RwV3d, combine_op: u32) {
    let trans = Affine3A::from_translation(translation.to_vec3());
    let next = combine_affine(matrix.to_affine3a(), trans, combine_op);
    let flags = match combine_op {
        RW_COMBINE_REPLACE => RW_MATRIX_TYPE_ORTHOGONAL | RW_MATRIX_TYPE_NORMAL,
        _ => matrix.flags & RW_MATRIX_TYPE_MASK,
    };
    matrix.set_from_affine3a(next, flags);
}

/// Applies a non-uniform scale by `scale` to `matrix`.
pub fn rw_matrix_scale(matrix: &mut RwMatrix, scale: RwV3d, combine_op: u32) {
    let sc = Affine3A::from_scale(scale.to_vec3());
    let next = combine_affine(matrix.to_affine3a(), sc, combine_op);
    let flags = match combine_op {
        RW_COMBINE_REPLACE => RW_MATRIX_TYPE_ORTHOGONAL,
        _ => matrix.flags & RW_MATRIX_TYPE_ORTHOGONAL,
    };
    matrix.set_from_affine3a(next, flags);
}

/// Inverts `src` into `dst`. Returns `false` if `src` is singular.
pub fn rw_matrix_invert(dst: &mut RwMatrix, src: &RwMatrix) -> bool {
    let det = src.to_mat3().determinant();
    if det.abs() <= f32::EPSILON {
        return false;
    }
    let inv = src.to_affine3a().inverse();
    let type_flags = src.flags & RW_MATRIX_TYPE_MASK;
    dst.set_from_affine3a(inv, type_flags);
    true
}

/// Registers `rw::plcore::RwMatrix*` symbolic shims into `table`.
pub fn register(table: &mut DispatchTable) {
    table.register_native_symbol(
        "rw::plcore::RwMatrixMultiply",
        Arc::new(|ctx, mem, _table| {
            let out_va = read_stack_arg(ctx, mem, 0)?;
            let left_va = read_stack_arg(ctx, mem, 1)?;
            let right_va = read_stack_arg(ctx, mem, 2)?;
            if out_va != 0 && left_va != 0 && right_va != 0 {
                let left = read_rw_matrix(mem, left_va)?;
                let right = read_rw_matrix(mem, right_va)?;
                let mut res = rw_matrix_multiply(&left, &right);
                // Preserve caller's existing upper flag bits if modifying in-place.
                if out_va == left_va || out_va == right_va {
                    let prev_flags = mem.read_u32(out_va.wrapping_add(0x0C))?;
                    res.flags = (prev_flags & !RW_MATRIX_TYPE_MASK & !RW_MATRIX_TYPE_IDENTITY)
                        | (res.flags & (RW_MATRIX_TYPE_MASK | RW_MATRIX_TYPE_IDENTITY));
                }
                write_rw_matrix(mem, out_va, &res)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, out_va)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::RwMatrixRotate",
        Arc::new(|ctx, mem, _table| {
            let mat_va = read_stack_arg(ctx, mem, 0)?;
            let axis_va = read_stack_arg(ctx, mem, 1)?;
            let angle_deg = f32::from_bits(read_stack_arg(ctx, mem, 2)?);
            let combine_op = read_stack_arg(ctx, mem, 3)?;
            if mat_va != 0 && axis_va != 0 {
                let mut mat = read_rw_matrix(mem, mat_va)?;
                let axis = read_rw_v3d(mem, axis_va)?;
                rw_matrix_rotate(&mut mat, axis, angle_deg, combine_op);
                write_rw_matrix(mem, mat_va, &mat)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, mat_va)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::RwMatrixTranslate",
        Arc::new(|ctx, mem, _table| {
            let mat_va = read_stack_arg(ctx, mem, 0)?;
            let trans_va = read_stack_arg(ctx, mem, 1)?;
            let combine_op = read_stack_arg(ctx, mem, 2)?;
            if mat_va != 0 && trans_va != 0 {
                let mut mat = read_rw_matrix(mem, mat_va)?;
                let trans = read_rw_v3d(mem, trans_va)?;
                rw_matrix_translate(&mut mat, trans, combine_op);
                write_rw_matrix(mem, mat_va, &mat)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, mat_va)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::RwMatrixScale",
        Arc::new(|ctx, mem, _table| {
            let mat_va = read_stack_arg(ctx, mem, 0)?;
            let scale_va = read_stack_arg(ctx, mem, 1)?;
            let combine_op = read_stack_arg(ctx, mem, 2)?;
            if mat_va != 0 && scale_va != 0 {
                let mut mat = read_rw_matrix(mem, mat_va)?;
                let scale = read_rw_v3d(mem, scale_va)?;
                rw_matrix_scale(&mut mat, scale, combine_op);
                write_rw_matrix(mem, mat_va, &mat)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, mat_va)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::RwMatrixInvert",
        Arc::new(|ctx, mem, _table| {
            let dst_va = read_stack_arg(ctx, mem, 0)?;
            let src_va = read_stack_arg(ctx, mem, 1)?;
            let retval = if dst_va != 0 && src_va != 0 {
                let src = read_rw_matrix(mem, src_va)?;
                let mut dst = read_rw_matrix(mem, dst_va)?;
                if rw_matrix_invert(&mut dst, &src) {
                    write_rw_matrix(mem, dst_va, &dst)?;
                    dst_va
                } else {
                    0
                }
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, retval)?;
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plcore::bavector::RwV3dTransformPoints;

    #[test]
    fn rw_matrix_preserves_flags_at_0x0c_and_transforms_points_accurately() {
        let mem = GuestMemory::new();
        let mat_va = 0x0021_0000;
        let sentinel_flags: u32 = 0xDEAD_0000 | RW_MATRIX_TYPE_ORTHOGONAL | RW_MATRIX_TYPE_NORMAL;

        let mut mat = RwMatrix::identity();
        mat.flags = sentinel_flags;
        rw_matrix_translate(&mut mat, RwV3d::new(10.0, -5.0, 2.0), RW_COMBINE_PRECONCAT);
        rw_matrix_rotate(&mut mat, RwV3d::new(0.0, 0.0, 1.0), 90.0, RW_COMBINE_PRECONCAT);

        // Upper tag bits at +0x0C must survive every mutation and never become float W.
        assert_eq!(mat.flags & 0xFFFF_0000, 0xDEAD_0000);
        write_rw_matrix(&mem, mat_va, &mat).unwrap();
        assert_eq!(mem.read_u32(mat_va + 0x0C).unwrap() & 0xFFFF_0000, 0xDEAD_0000);
        assert_ne!(mem.read_u32(mat_va + 0x0C).unwrap(), 0.0f32.to_bits());
        assert_ne!(mem.read_u32(mat_va + 0x0C).unwrap(), 1.0f32.to_bits());

        // Transform a point through `mat` (translate then rotate Z by +90 deg in preconcat local space).
        let input = [RwV3d::new(1.0, 0.0, 0.0)];
        let mut output = [RwV3d::default()];
        RwV3dTransformPoints(&mut output, &input, &mat);
        assert!((output[0].x - 10.0).abs() < 1e-5);
        assert!((output[0].y - (-4.0)).abs() < 1e-5);
        assert!((output[0].z - 2.0).abs() < 1e-5);

        // Invert and round-trip the point back to original coordinates.
        let mut inv = RwMatrix::identity();
        inv.flags = 0xBEEC_0000 | RW_MATRIX_TYPE_IDENTITY;
        assert!(rw_matrix_invert(&mut inv, &mat));
        assert_eq!(inv.flags & 0xFFFC_0000, 0xBEEC_0000);
        assert_eq!(inv.flags & RW_MATRIX_TYPE_IDENTITY, 0);

        let mut roundtrip = [RwV3d::default()];
        RwV3dTransformPoints(&mut roundtrip, &output, &inv);
        assert!((roundtrip[0].x - input[0].x).abs() < 1e-5);
        assert!((roundtrip[0].y - input[0].y).abs() < 1e-5);
        assert!((roundtrip[0].z - input[0].z).abs() < 1e-5);
    }
}
