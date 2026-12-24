//! Portable RenderWare 3.6 axis-aligned bounding box helpers and shims (`babbox`).

use std::sync::Arc;

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};
use glam::Vec3;

/// Size of a guest `RwBBox` struct (`sup: RwV3d` at `+0x00`, `inf: RwV3d` at `+0x0C`).
pub const RW_BBOX_SIZE: u32 = 24;

/// RenderWare axis-aligned bounding box (`inf` = minimum corner, `sup` = maximum corner).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RwBBox {
    pub sup: Vec3,
    pub inf: Vec3,
}

impl RwBBox {
    /// Initializes a bounding box around a single seed point.
    pub fn initialize(point: Vec3) -> Self {
        Self {
            sup: point,
            inf: point,
        }
    }

    /// Expands this bounding box to include `point`.
    pub fn add_point(&mut self, point: Vec3) {
        self.inf = self.inf.min(point);
        self.sup = self.sup.max(point);
    }

    /// Returns `true` if `point` lies inside or on the boundary of this bounding box.
    pub fn contains_point(&self, point: Vec3) -> bool {
        point.x >= self.inf.x
            && point.x <= self.sup.x
            && point.y >= self.inf.y
            && point.y <= self.sup.y
            && point.z >= self.inf.z
            && point.z <= self.sup.z
    }
}

/// Reads a `RwV3d` from guest memory at `va`.
pub fn read_rw_v3d(mem: &GuestMemory, va: u32) -> Result<Vec3, MemFault> {
    let x = mem.read_f32(va)?;
    let y = mem.read_f32(va.wrapping_add(0x04))?;
    let z = mem.read_f32(va.wrapping_add(0x08))?;
    Ok(Vec3::new(x, y, z))
}

/// Reads a `RwBBox` (`sup` at `+0x00`, `inf` at `+0x0C`) from guest memory at `va`.
pub fn read_rw_bbox(mem: &GuestMemory, va: u32) -> Result<RwBBox, MemFault> {
    let sup = read_rw_v3d(mem, va)?;
    let inf = read_rw_v3d(mem, va.wrapping_add(0x0C))?;
    Ok(RwBBox { sup, inf })
}

/// Writes a `RwBBox` (`sup` at `+0x00`, `inf` at `+0x0C`) into guest memory at `va`.
pub fn write_rw_bbox(mem: &GuestMemory, va: u32, bbox: &RwBBox) -> Result<(), MemFault> {
    mem.write_f32(va, bbox.sup.x)?;
    mem.write_f32(va.wrapping_add(0x04), bbox.sup.y)?;
    mem.write_f32(va.wrapping_add(0x08), bbox.sup.z)?;
    mem.write_f32(va.wrapping_add(0x0C), bbox.inf.x)?;
    mem.write_f32(va.wrapping_add(0x10), bbox.inf.y)?;
    mem.write_f32(va.wrapping_add(0x14), bbox.inf.z)?;
    Ok(())
}

/// Registers portable RenderWare `RwBBox` shims into `table`.
pub fn register(table: &mut DispatchTable) {
    // RwBBoxInitialize(boundingBox, vertex) -> boundingBox
    table.register_native_symbol(
        "rw::core::RwBBoxInitialize",
        Arc::new(|ctx, mem, _table| {
            let bbox_va = read_stack_arg(ctx, mem, 0)?;
            let point_va = read_stack_arg(ctx, mem, 1)?;
            if bbox_va == 0 || point_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }
            let pt = read_rw_v3d(mem, point_va)?;
            let bbox = RwBBox::initialize(pt);
            write_rw_bbox(mem, bbox_va, &bbox)?;
            return_with_abi(ctx, mem, Abi::Cdecl, bbox_va)?;
            Ok(())
        }),
    );

    // RwBBoxAddPoint(boundingBox, vertex) -> boundingBox
    table.register_native_symbol(
        "rw::core::RwBBoxAddPoint",
        Arc::new(|ctx, mem, _table| {
            let bbox_va = read_stack_arg(ctx, mem, 0)?;
            let point_va = read_stack_arg(ctx, mem, 1)?;
            if bbox_va == 0 || point_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }
            let mut bbox = read_rw_bbox(mem, bbox_va)?;
            let pt = read_rw_v3d(mem, point_va)?;
            bbox.add_point(pt);
            write_rw_bbox(mem, bbox_va, &bbox)?;
            return_with_abi(ctx, mem, Abi::Cdecl, bbox_va)?;
            Ok(())
        }),
    );

    // RwBBoxContainsPoint(boundingBox, vertex) -> RwBool
    table.register_native_symbol(
        "rw::core::RwBBoxContainsPoint",
        Arc::new(|ctx, mem, _table| {
            let bbox_va = read_stack_arg(ctx, mem, 0)?;
            let point_va = read_stack_arg(ctx, mem, 1)?;
            if bbox_va == 0 || point_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }
            let bbox = read_rw_bbox(mem, bbox_va)?;
            let pt = read_rw_v3d(mem, point_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(bbox.contains_point(pt)))?;
            Ok(())
        }),
    );
}
