//! RenderWare 3.6 `plcore` color types and shims (`bacolor`).

use std::sync::Arc;

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

/// Guest-RAM layout of RenderWare 3.6 `RwRGBA` (4 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RwRGBA {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub alpha: u8,
}

const _: () = assert!(std::mem::size_of::<RwRGBA>() == 4);

impl RwRGBA {
    /// Creates a new 8-bit per channel RGBA color.
    #[inline]
    pub const fn new(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self {
            red,
            green,
            blue,
            alpha,
        }
    }

    /// Converts this 8-bit color to normalized floating-point [`RwRGBAReal`].
    #[inline]
    pub fn to_real(self) -> RwRGBAReal {
        RwRGBAReal {
            red: f32::from(self.red) / 255.0,
            green: f32::from(self.green) / 255.0,
            blue: f32::from(self.blue) / 255.0,
            alpha: f32::from(self.alpha) / 255.0,
        }
    }
}

/// Guest-RAM layout of RenderWare 3.6 `RwRGBAReal` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RwRGBAReal {
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub alpha: f32,
}

const _: () = assert!(std::mem::size_of::<RwRGBAReal>() == 16);

impl RwRGBAReal {
    /// Creates a new floating-point RGBA color.
    #[inline]
    pub const fn new(red: f32, green: f32, blue: f32, alpha: f32) -> Self {
        Self {
            red,
            green,
            blue,
            alpha,
        }
    }

    /// Clamps each channel to `[0.0, 1.0]` and converts to 8-bit [`RwRGBA`].
    #[inline]
    pub fn to_rgba(self) -> RwRGBA {
        RwRGBA {
            red: (self.red.clamp(0.0, 1.0) * 255.0).round() as u8,
            green: (self.green.clamp(0.0, 1.0) * 255.0).round() as u8,
            blue: (self.blue.clamp(0.0, 1.0) * 255.0).round() as u8,
            alpha: (self.alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
        }
    }
}

/// Reads an `RwRGBA` from guest memory at `va`.
pub fn read_rw_rgba(mem: &GuestMemory, va: u32) -> Result<RwRGBA, MemFault> {
    Ok(RwRGBA {
        red: mem.read_u8(va)?,
        green: mem.read_u8(va.wrapping_add(1))?,
        blue: mem.read_u8(va.wrapping_add(2))?,
        alpha: mem.read_u8(va.wrapping_add(3))?,
    })
}

/// Writes an `RwRGBA` to guest memory at `va`.
pub fn write_rw_rgba(mem: &GuestMemory, va: u32, c: RwRGBA) -> Result<(), MemFault> {
    mem.write_u8(va, c.red)?;
    mem.write_u8(va.wrapping_add(1), c.green)?;
    mem.write_u8(va.wrapping_add(2), c.blue)?;
    mem.write_u8(va.wrapping_add(3), c.alpha)
}

/// Reads an `RwRGBAReal` from guest memory at `va`.
pub fn read_rw_rgba_real(mem: &GuestMemory, va: u32) -> Result<RwRGBAReal, MemFault> {
    Ok(RwRGBAReal {
        red: mem.read_f32(va)?,
        green: mem.read_f32(va.wrapping_add(0x04))?,
        blue: mem.read_f32(va.wrapping_add(0x08))?,
        alpha: mem.read_f32(va.wrapping_add(0x0C))?,
    })
}

/// Writes an `RwRGBAReal` to guest memory at `va`.
pub fn write_rw_rgba_real(mem: &GuestMemory, va: u32, c: RwRGBAReal) -> Result<(), MemFault> {
    mem.write_f32(va, c.red)?;
    mem.write_f32(va.wrapping_add(0x04), c.green)?;
    mem.write_f32(va.wrapping_add(0x08), c.blue)?;
    mem.write_f32(va.wrapping_add(0x0C), c.alpha)
}

/// Registers `rw::plcore::RwRGBAReal*` / `RwRGBA*` symbolic shims into `table`.
pub fn register(table: &mut DispatchTable) {
    table.register_native_symbol(
        "rw::plcore::RwRGBARealFromRwRGBA",
        Arc::new(|ctx, mem, _table| {
            let out_va = read_stack_arg(ctx, mem, 0)?;
            let in_va = read_stack_arg(ctx, mem, 1)?;
            if out_va != 0 && in_va != 0 {
                let c = read_rw_rgba(mem, in_va)?;
                write_rw_rgba_real(mem, out_va, c.to_real())?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, out_va)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::RwRGBAFromRwRGBAReal",
        Arc::new(|ctx, mem, _table| {
            let out_va = read_stack_arg(ctx, mem, 0)?;
            let in_va = read_stack_arg(ctx, mem, 1)?;
            if out_va != 0 && in_va != 0 {
                let c = read_rw_rgba_real(mem, in_va)?;
                write_rw_rgba(mem, out_va, c.to_rgba())?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, out_va)?;
            Ok(())
        }),
    );
}
