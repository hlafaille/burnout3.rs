//! RenderWare 3.6 `plcore` 2D and 3D vector types and shims (`bavector`).

use std::sync::Arc;

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};
use glam::Vec3;

use super::bamatrix::{RwMatrix, read_rw_matrix};

/// Guest-RAM layout of RenderWare 3.6 `RwV2d` (8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RwV2d {
    pub x: f32,
    pub y: f32,
}

const _: () = assert!(std::mem::size_of::<RwV2d>() == 8);

impl RwV2d {
    /// Creates a new 2D vector.
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Guest-RAM layout of RenderWare 3.6 `RwV3d` (12 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RwV3d {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

const _: () = assert!(std::mem::size_of::<RwV3d>() == 12);

impl RwV3d {
    /// Creates a new 3D vector.
    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    /// Converts this guest `RwV3d` to a [`glam::Vec3`].
    #[inline]
    pub const fn to_vec3(self) -> Vec3 {
        Vec3::new(self.x, self.y, self.z)
    }

    /// Converts a [`glam::Vec3`] into a guest `RwV3d`.
    #[inline]
    pub const fn from_vec3(v: Vec3) -> Self {
        Self {
            x: v.x,
            y: v.y,
            z: v.z,
        }
    }
}

/// Reads an `RwV2d` from guest memory at `va`.
pub fn read_rw_v2d(mem: &GuestMemory, va: u32) -> Result<RwV2d, MemFault> {
    Ok(RwV2d {
        x: mem.read_f32(va)?,
        y: mem.read_f32(va.wrapping_add(0x04))?,
    })
}

/// Writes an `RwV2d` to guest memory at `va`.
pub fn write_rw_v2d(mem: &GuestMemory, va: u32, v: RwV2d) -> Result<(), MemFault> {
    mem.write_f32(va, v.x)?;
    mem.write_f32(va.wrapping_add(0x04), v.y)
}

/// Reads an `RwV3d` from guest memory at `va`.
pub fn read_rw_v3d(mem: &GuestMemory, va: u32) -> Result<RwV3d, MemFault> {
    Ok(RwV3d {
        x: mem.read_f32(va)?,
        y: mem.read_f32(va.wrapping_add(0x04))?,
        z: mem.read_f32(va.wrapping_add(0x08))?,
    })
}

/// Writes an `RwV3d` to guest memory at `va`.
pub fn write_rw_v3d(mem: &GuestMemory, va: u32, v: RwV3d) -> Result<(), MemFault> {
    mem.write_f32(va, v.x)?;
    mem.write_f32(va.wrapping_add(0x04), v.y)?;
    mem.write_f32(va.wrapping_add(0x08), v.z)
}

/// Computes the Euclidean length of `v`.
#[inline]
pub fn rw_v3d_length(v: RwV3d) -> f32 {
    v.to_vec3().length()
}

/// Normalizes `v`, returning `(normalized, original_length)`.
///
/// If the vector length is zero, returns `(v, 0.0)` matching RW36 behavior.
#[inline]
pub fn rw_v3d_normalize(v: RwV3d) -> (RwV3d, f32) {
    let vec = v.to_vec3();
    let len = vec.length();
    if len == 0.0 {
        (v, 0.0)
    } else {
        (RwV3d::from_vec3(vec / len), len)
    }
}

/// Transforms an array of 3D points by `matrix` (affine: includes `pos` translation).
#[allow(non_snake_case)]
pub fn RwV3dTransformPoints(points_out: &mut [RwV3d], points_in: &[RwV3d], matrix: &RwMatrix) {
    let affine = matrix.to_affine3a();
    for (dst, src) in points_out.iter_mut().zip(points_in.iter()) {
        *dst = RwV3d::from_vec3(affine.transform_point3(src.to_vec3()));
    }
}

/// Transforms an array of 3D direction vectors by `matrix` (linear only: excludes `pos`).
#[allow(non_snake_case)]
pub fn RwV3dTransformVectors(vectors_out: &mut [RwV3d], vectors_in: &[RwV3d], matrix: &RwMatrix) {
    let linear = matrix.to_mat3();
    for (dst, src) in vectors_out.iter_mut().zip(vectors_in.iter()) {
        *dst = RwV3d::from_vec3(linear.mul_vec3(src.to_vec3()));
    }
}

/// Normalizes `in_vec` into `out_vec` and returns the original length.
#[allow(non_snake_case)]
pub fn RwV3dNormalize(out_vec: &mut RwV3d, in_vec: &RwV3d) -> f32 {
    let (norm, len) = rw_v3d_normalize(*in_vec);
    *out_vec = norm;
    len
}

/// Returns the Euclidean length of `in_vec`.
#[allow(non_snake_case)]
pub fn RwV3dLength(in_vec: &RwV3d) -> f32 {
    rw_v3d_length(*in_vec)
}

/// Registers `rw::plcore::RwV3d*` symbolic shims into `table`.
pub fn register(table: &mut DispatchTable) {
    table.register_native_symbol(
        "rw::plcore::RwV3dTransformPoints",
        Arc::new(|ctx, mem, _table| {
            let out_va = read_stack_arg(ctx, mem, 0)?;
            let in_va = read_stack_arg(ctx, mem, 1)?;
            let count = read_stack_arg(ctx, mem, 2)? as i32;
            let mat_va = read_stack_arg(ctx, mem, 3)?;

            if out_va != 0 && in_va != 0 && mat_va != 0 && count > 0 {
                let matrix = read_rw_matrix(mem, mat_va)?;
                let affine = matrix.to_affine3a();
                // Read first so in-place aliasing (`out_va == in_va`) is handled safely.
                let mut tmp = Vec::with_capacity(count as usize);
                for i in 0..(count as u32) {
                    let src = read_rw_v3d(mem, in_va.wrapping_add(i.wrapping_mul(12)))?;
                    tmp.push(RwV3d::from_vec3(affine.transform_point3(src.to_vec3())));
                }
                for (i, v) in tmp.into_iter().enumerate() {
                    write_rw_v3d(mem, out_va.wrapping_add((i as u32).wrapping_mul(12)), v)?;
                }
            }

            return_with_abi(ctx, mem, Abi::Cdecl, out_va)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::RwV3dTransformVectors",
        Arc::new(|ctx, mem, _table| {
            let out_va = read_stack_arg(ctx, mem, 0)?;
            let in_va = read_stack_arg(ctx, mem, 1)?;
            let count = read_stack_arg(ctx, mem, 2)? as i32;
            let mat_va = read_stack_arg(ctx, mem, 3)?;

            if out_va != 0 && in_va != 0 && mat_va != 0 && count > 0 {
                let matrix = read_rw_matrix(mem, mat_va)?;
                let linear = matrix.to_mat3();
                let mut tmp = Vec::with_capacity(count as usize);
                for i in 0..(count as u32) {
                    let src = read_rw_v3d(mem, in_va.wrapping_add(i.wrapping_mul(12)))?;
                    tmp.push(RwV3d::from_vec3(linear.mul_vec3(src.to_vec3())));
                }
                for (i, v) in tmp.into_iter().enumerate() {
                    write_rw_v3d(mem, out_va.wrapping_add((i as u32).wrapping_mul(12)), v)?;
                }
            }

            return_with_abi(ctx, mem, Abi::Cdecl, out_va)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::RwV3dNormalize",
        Arc::new(|ctx, mem, _table| {
            let out_va = read_stack_arg(ctx, mem, 0)?;
            let in_va = read_stack_arg(ctx, mem, 1)?;

            let len = if out_va != 0 && in_va != 0 {
                let src = read_rw_v3d(mem, in_va)?;
                let (norm, len) = rw_v3d_normalize(src);
                write_rw_v3d(mem, out_va, norm)?;
                len
            } else {
                0.0
            };

            ctx.fpu.push(f64::from(len));
            return_with_abi(ctx, mem, Abi::Cdecl, len.to_bits())?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::RwV3dLength",
        Arc::new(|ctx, mem, _table| {
            let in_va = read_stack_arg(ctx, mem, 0)?;
            let len = if in_va != 0 {
                let src = read_rw_v3d(mem, in_va)?;
                rw_v3d_length(src)
            } else {
                0.0
            };

            ctx.fpu.push(f64::from(len));
            return_with_abi(ctx, mem, Abi::Cdecl, len.to_bits())?;
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plcore::bamatrix::write_rw_matrix;
    use b3_runtime::{CpuContext, DefaultMode, SymbolDef, SymbolManifest};

    #[test]
    fn bavector_length_normalize_and_shim_roundtrip() {
        let v = RwV3d::new(3.0, 4.0, 0.0);
        assert!((RwV3dLength(&v) - 5.0).abs() < 1e-6);

        let mut out = RwV3d::default();
        let len = RwV3dNormalize(&mut out, &v);
        assert!((len - 5.0).abs() < 1e-6);
        assert!((out.x - 0.6).abs() < 1e-6);
        assert!((out.y - 0.8).abs() < 1e-6);
        assert!((out.z - 0.0).abs() < 1e-6);

        // Zero vector normalizes to zero with length 0.0.
        let zero = RwV3d::default();
        let mut zero_out = RwV3d::new(1.0, 2.0, 3.0);
        assert_eq!(RwV3dNormalize(&mut zero_out, &zero), 0.0);
        assert_eq!(zero_out, zero);

        // Verify guest shim dispatch for transform points/vectors, length, and normalize.
        let mem = GuestMemory::new();
        let mut table = DispatchTable::new();
        register(&mut table);

        let manifest = SymbolManifest {
            symbols: vec![
                SymbolDef {
                    key: "rw::plcore::RwV3dTransformPoints".into(),
                    va: 0x0041_0000,
                    size: 0x10,
                    module: "plcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
                SymbolDef {
                    key: "rw::plcore::RwV3dTransformVectors".into(),
                    va: 0x0041_0010,
                    size: 0x10,
                    module: "plcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
                SymbolDef {
                    key: "rw::plcore::RwV3dNormalize".into(),
                    va: 0x0041_0020,
                    size: 0x10,
                    module: "plcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
                SymbolDef {
                    key: "rw::plcore::RwV3dLength".into(),
                    va: 0x0041_0030,
                    size: 0x10,
                    module: "plcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
            ],
        };
        table.bind_manifest(&manifest);

        let mut ctx = CpuContext::new(0x0010_0000, 0x0030_0000);
        let mat_va = 0x0020_0000;
        let in_va = 0x0020_0100;
        let out_va = 0x0020_0200;

        let mut mat = RwMatrix::identity();
        mat.pos = RwV3d::new(10.0, 20.0, 30.0);
        write_rw_matrix(&mem, mat_va, &mat).unwrap();
        write_rw_v3d(&mem, in_va, RwV3d::new(3.0, 4.0, 0.0)).unwrap();

        let len_bits = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, 0x0041_0030, &[in_va])
            .unwrap();
        assert!((f32::from_bits(len_bits) - 5.0).abs() < 1e-6);

        let norm_len_bits = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, 0x0041_0020, &[out_va, in_va])
            .unwrap();
        assert!((f32::from_bits(norm_len_bits) - 5.0).abs() < 1e-6);
        let norm_out = read_rw_v3d(&mem, out_va).unwrap();
        assert!((norm_out.x - 0.6).abs() < 1e-6);
        assert!((norm_out.y - 0.8).abs() < 1e-6);

        // Points include translation; vectors exclude translation.
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Cdecl,
                0x0041_0000,
                &[out_va, in_va, 1, mat_va],
            )
            .unwrap();
        assert_eq!(read_rw_v3d(&mem, out_va).unwrap(), RwV3d::new(13.0, 24.0, 30.0));

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Cdecl,
                0x0041_0010,
                &[out_va, in_va, 1, mat_va],
            )
            .unwrap();
        assert_eq!(read_rw_v3d(&mem, out_va).unwrap(), RwV3d::new(3.0, 4.0, 0.0));
    }
}
