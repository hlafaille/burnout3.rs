//! RenderWare 3.6 `RwImage` RGBA ↔ Xbox raster format conversion helpers (`ImageToRaster`).

use std::sync::{Arc, Mutex};

use b3_gpu_bridge::texture::{
    TexDecodeError, XboxTexFormat, decode_xbox_texture_to_rgba8, swizzle_rect,
};
use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

use super::xbraster::{RwRasterFormat, XboxRasterExt, XboxRasterTable, rw_raster_format_to_xbox};

/// Converts tightly packed linear RGBA8 bytes to linear A8R8G8B8 (`[B, G, R, A]` in LE memory).
pub fn rgba8_to_argb8_linear(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    out
}

/// Converts linear A8R8G8B8 (`[B, G, R, A]` in LE memory) bytes to linear RGBA8.
pub fn argb8_linear_to_rgba8(argb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(argb.len());
    for px in argb.chunks_exact(4) {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    out
}

/// Converts tightly packed linear RGBA8 bytes to little-endian RGB565.
pub fn rgba8_to_rgb565_linear(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((rgba.len() / 4) * 2);
    for px in rgba.chunks_exact(4) {
        let r = u16::from(px[0] >> 3);
        let g = u16::from(px[1] >> 2);
        let b = u16::from(px[2] >> 3);
        let packed = (r << 11) | (g << 5) | b;
        out.extend_from_slice(&packed.to_le_bytes());
    }
    out
}

/// Converts tightly packed linear RGBA8 bytes to little-endian A1R5G5B5.
pub fn rgba8_to_a1r5g5b5_linear(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((rgba.len() / 4) * 2);
    for px in rgba.chunks_exact(4) {
        let a = if px[3] >= 128 { 1u16 } else { 0u16 };
        let r = u16::from(px[0] >> 3);
        let g = u16::from(px[1] >> 3);
        let b = u16::from(px[2] >> 3);
        let packed = (a << 15) | (r << 10) | (g << 5) | b;
        out.extend_from_slice(&packed.to_le_bytes());
    }
    out
}

/// Converts tightly packed linear RGBA8 bytes to little-endian A4R4G4B4.
pub fn rgba8_to_a4r4g4b4_linear(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((rgba.len() / 4) * 2);
    for px in rgba.chunks_exact(4) {
        let a = u16::from(px[3] >> 4);
        let r = u16::from(px[0] >> 4);
        let g = u16::from(px[1] >> 4);
        let b = u16::from(px[2] >> 4);
        let packed = (a << 12) | (r << 8) | (g << 4) | b;
        out.extend_from_slice(&packed.to_le_bytes());
    }
    out
}

/// Converts linear RGBA8 image pixels into the requested Xbox raster pixel layout.
pub fn rgba8_to_xbox_raster(
    rgba: &[u8],
    width: u32,
    height: u32,
    target_fmt: XboxTexFormat,
) -> Result<Vec<u8>, TexDecodeError> {
    let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
    if width == 0 || height == 0 {
        return Err(TexDecodeError::InvalidDimensions { width, height });
    }
    if rgba.len() < expected {
        return Err(TexDecodeError::BufferTooSmall {
            expected,
            actual: rgba.len(),
        });
    }
    let src = &rgba[..expected];
    match target_fmt {
        XboxTexFormat::LinearA8R8G8B8 => Ok(rgba8_to_argb8_linear(src)),
        XboxTexFormat::LinearR5G6B5 => Ok(rgba8_to_rgb565_linear(src)),
        XboxTexFormat::A8R8G8B8 | XboxTexFormat::X8R8G8B8 => {
            if !width.is_power_of_two() || !height.is_power_of_two() {
                return Err(TexDecodeError::InvalidDimensions { width, height });
            }
            let mut lin = rgba8_to_argb8_linear(src);
            if target_fmt == XboxTexFormat::X8R8G8B8 {
                for px in lin.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
            Ok(swizzle_rect(&lin, width, height, 4))
        }
        XboxTexFormat::R5G6B5 => {
            if !width.is_power_of_two() || !height.is_power_of_two() {
                return Err(TexDecodeError::InvalidDimensions { width, height });
            }
            let lin = rgba8_to_rgb565_linear(src);
            Ok(swizzle_rect(&lin, width, height, 2))
        }
        XboxTexFormat::A1R5G5B5 => {
            if !width.is_power_of_two() || !height.is_power_of_two() {
                return Err(TexDecodeError::InvalidDimensions { width, height });
            }
            let lin = rgba8_to_a1r5g5b5_linear(src);
            Ok(swizzle_rect(&lin, width, height, 2))
        }
        XboxTexFormat::A4R4G4B4 => {
            if !width.is_power_of_two() || !height.is_power_of_two() {
                return Err(TexDecodeError::InvalidDimensions { width, height });
            }
            let lin = rgba8_to_a4r4g4b4_linear(src);
            Ok(swizzle_rect(&lin, width, height, 2))
        }
        _ => Ok(rgba8_to_argb8_linear(src)),
    }
}

/// Converts Xbox raster pixels into tightly packed linear RGBA8.
pub fn xbox_raster_to_rgba8(
    src: &[u8],
    width: u32,
    height: u32,
    fmt: XboxTexFormat,
    palette_bgra: Option<&[[u8; 4]; 256]>,
) -> Result<Vec<u8>, TexDecodeError> {
    decode_xbox_texture_to_rgba8(src, width, height, fmt, palette_bgra)
}

/// Converts `rgba` into `target_fmt` and stores the result inside `ext`.
pub fn image_to_raster(
    ext: &mut XboxRasterExt,
    rgba: &[u8],
    target_fmt: XboxTexFormat,
) -> Result<(), TexDecodeError> {
    let encoded = rgba8_to_xbox_raster(rgba, ext.width, ext.height, target_fmt)?;
    ext.tex_format = target_fmt;
    ext.pixels = encoded;
    ext.dirty = true;
    Ok(())
}

/// Registers `rw::driver_xbox::ImageToRaster` and `rw::driver_xbox::ImageFindRasterFormat`.
pub fn register(table: &mut DispatchTable, rasters: Arc<Mutex<XboxRasterTable>>) {
    // ImageToRaster(raster_va, image_rgba_ptr, image_byte_len) -> raster_va / 0
    table.register_native_symbol(
        "rw::driver_xbox::ImageToRaster",
        Arc::new(move |ctx, mem, _table| {
            let raster_va = read_stack_arg(ctx, mem, 0)?;
            let image_ptr = read_stack_arg(ctx, mem, 1)?;
            let image_len = read_stack_arg(ctx, mem, 2)? as usize;
            if raster_va == 0 || image_ptr == 0 || image_len == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }

            let mut rgba = vec![0u8; image_len];
            mem.read_bytes(image_ptr, &mut rgba)?;

            let ok = {
                let mut guard = rasters.lock().expect("XboxRasterTable mutex poisoned");
                if let Some(ext) = guard.get_mut(raster_va) {
                    let target = rw_raster_format_to_xbox(ext.format);
                    image_to_raster(ext, &rgba, target).is_ok()
                } else {
                    false
                }
            };
            return_with_abi(ctx, mem, Abi::Cdecl, if ok { raster_va } else { 0 })?;
            Ok(())
        }),
    );

    // ImageFindRasterFormat(has_alpha, out_format_ptr) -> 1
    table.register_native_symbol(
        "rw::driver_xbox::ImageFindRasterFormat",
        Arc::new(move |ctx, mem, _table| {
            let has_alpha = read_stack_arg(ctx, mem, 0)? != 0;
            let out_format_ptr = read_stack_arg(ctx, mem, 1)?;
            let fmt = if has_alpha {
                RwRasterFormat::C8888
            } else {
                RwRasterFormat::C888
            };
            if out_format_ptr != 0 {
                mem.write_u32(out_format_ptr, fmt)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_roundtrips_through_swizzled_argb8() {
        let rgba = [
            255, 0, 0, 255, // red
            0, 255, 0, 128, // green
            0, 0, 255, 64,  // blue
            255, 255, 0, 255, // yellow
        ];
        let encoded = rgba8_to_xbox_raster(&rgba, 2, 2, XboxTexFormat::A8R8G8B8).unwrap();
        let decoded = xbox_raster_to_rgba8(&encoded, 2, 2, XboxTexFormat::A8R8G8B8, None).unwrap();
        assert_eq!(decoded, rgba);
    }

    #[test]
    fn rgba_converts_to_rgb565_linear() {
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255];
        let encoded = rgba8_to_xbox_raster(&rgba, 2, 1, XboxTexFormat::LinearR5G6B5).unwrap();
        assert_eq!(encoded.len(), 4);
        assert_eq!(u16::from_le_bytes([encoded[0], encoded[1]]), 0xF800);
        assert_eq!(u16::from_le_bytes([encoded[2], encoded[3]]), 0x07E0);
    }
}
