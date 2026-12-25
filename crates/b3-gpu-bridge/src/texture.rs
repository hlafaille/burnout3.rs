//! Xbox NV2A texture unswizzling and format decoding to linear RGBA8.

use std::fmt;

/// Supported Xbox NV2A / D3D8 texture formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum XboxTexFormat {
    A8R8G8B8,
    X8R8G8B8,
    R5G6B5,
    A1R5G5B5,
    A4R4G4B4,
    P8,
    V8U8,
    Dxt1,
    Dxt3,
    Dxt5,
    LinearA8R8G8B8,
    LinearR5G6B5,
    Yuy2,
}

impl XboxTexFormat {
    /// Byte footprint of a single Xbox mip. Blocks smaller than 4×4 still
    /// occupy an entire DXT block.
    pub fn level_size(self, width: u32, height: u32) -> usize {
        let w = width as usize;
        let h = height as usize;
        match self {
            Self::Dxt1 => w.div_ceil(4) * h.div_ceil(4) * 8,
            Self::Dxt3 | Self::Dxt5 => w.div_ceil(4) * h.div_ceil(4) * 16,
            Self::A8R8G8B8 | Self::X8R8G8B8 | Self::LinearA8R8G8B8 => w * h * 4,
            Self::P8 => w * h,
            Self::V8U8
            | Self::R5G6B5
            | Self::A1R5G5B5
            | Self::A4R4G4B4
            | Self::LinearR5G6B5
            | Self::Yuy2 => w * h * 2,
        }
    }
}

/// Errors produced when decoding an Xbox texture to RGBA8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TexDecodeError {
    BufferTooSmall { expected: usize, actual: usize },
    MissingPalette,
    InvalidDimensions { width: u32, height: u32 },
}

impl fmt::Display for TexDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooSmall { expected, actual } => {
                write!(
                    f,
                    "texture source buffer too small: expected {expected} bytes, got {actual}"
                )
            }
            Self::MissingPalette => write!(f, "P8 paletted texture requires a 256-entry palette"),
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid texture dimensions: {width}x{height}")
            }
        }
    }
}

impl std::error::Error for TexDecodeError {}

/// Compute NV2A Morton (Z-order) bit masks for a texture of size `width x height`.
///
/// Interleaves X and Y bits up to `min(width, height)` and places remaining higher
/// bits sequentially along the longer dimension. For example, for `8x2`, `x` occupies
/// bits `0, 2, 3` (`0b1101`) and `y` occupies bit `1` (`0b0010`).
fn generate_swizzle_masks(width: u32, height: u32) -> (u32, u32) {
    let mut mask_x = 0u32;
    let mut mask_y = 0u32;
    let mut bit = 1u32;
    let mut mask_bit = 1u32;

    while bit < width || bit < height {
        if bit < width {
            mask_x |= mask_bit;
            mask_bit <<= 1;
        }
        if bit < height {
            mask_y |= mask_bit;
            mask_bit <<= 1;
        }
        bit <<= 1;
    }

    (mask_x, mask_y)
}

/// Unswizzle a Morton-ordered (NV2A) rectangle into linear row-major order.
pub fn unswizzle_rect(src: &[u8], width: u32, height: u32, bytes_per_pixel: usize) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let total = w.saturating_mul(h).saturating_mul(bytes_per_pixel);
    let mut dst = vec![0u8; total];
    if w == 0 || h == 0 || bytes_per_pixel == 0 {
        return dst;
    }

    let (mask_x, mask_y) = generate_swizzle_masks(width, height);
    let mut v = 0u32;
    for y in 0..h {
        let mut u = 0u32;
        for x in 0..w {
            let src_idx = ((u | v) as usize) * bytes_per_pixel;
            let dst_idx = (y * w + x) * bytes_per_pixel;
            if src_idx + bytes_per_pixel <= src.len() {
                dst[dst_idx..dst_idx + bytes_per_pixel]
                    .copy_from_slice(&src[src_idx..src_idx + bytes_per_pixel]);
            }
            u = (u.wrapping_sub(mask_x)) & mask_x;
        }
        v = (v.wrapping_sub(mask_y)) & mask_y;
    }

    dst
}

/// Swizzle a linear row-major rectangle into Morton-ordered (NV2A) layout.
pub fn swizzle_rect(src: &[u8], width: u32, height: u32, bytes_per_pixel: usize) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let total = w.saturating_mul(h).saturating_mul(bytes_per_pixel);
    let mut dst = vec![0u8; total];
    if w == 0 || h == 0 || bytes_per_pixel == 0 {
        return dst;
    }

    let (mask_x, mask_y) = generate_swizzle_masks(width, height);
    let mut v = 0u32;
    for y in 0..h {
        let mut u = 0u32;
        for x in 0..w {
            let src_idx = (y * w + x) * bytes_per_pixel;
            let dst_idx = ((u | v) as usize) * bytes_per_pixel;
            if src_idx + bytes_per_pixel <= src.len() && dst_idx + bytes_per_pixel <= dst.len() {
                dst[dst_idx..dst_idx + bytes_per_pixel]
                    .copy_from_slice(&src[src_idx..src_idx + bytes_per_pixel]);
            }
            u = (u.wrapping_sub(mask_x)) & mask_x;
        }
        v = (v.wrapping_sub(mask_y)) & mask_y;
    }

    dst
}

#[inline]
fn expand_4_to_8(v: u8) -> u8 {
    (v << 4) | v
}

#[inline]
fn expand_5_to_8(v: u8) -> u8 {
    (v << 3) | (v >> 2)
}

#[inline]
fn expand_6_to_8(v: u8) -> u8 {
    (v << 2) | (v >> 4)
}

#[inline]
fn decode_rgb565(c: u16) -> [u8; 4] {
    let r = expand_5_to_8(((c >> 11) & 0x1F) as u8);
    let g = expand_6_to_8(((c >> 5) & 0x3F) as u8);
    let b = expand_5_to_8((c & 0x1F) as u8);
    [r, g, b, 255]
}

#[inline]
fn decode_dxt_color_block(block: &[u8], force_four_color: bool) -> [[u8; 4]; 4] {
    let c0 = u16::from_le_bytes([block[0], block[1]]);
    let c1 = u16::from_le_bytes([block[2], block[3]]);
    let col0 = decode_rgb565(c0);
    let col1 = decode_rgb565(c1);

    let (col2, col3) = if force_four_color || c0 > c1 {
        let c2 = [
            ((2 * u16::from(col0[0]) + u16::from(col1[0])) / 3) as u8,
            ((2 * u16::from(col0[1]) + u16::from(col1[1])) / 3) as u8,
            ((2 * u16::from(col0[2]) + u16::from(col1[2])) / 3) as u8,
            255,
        ];
        let c3 = [
            ((u16::from(col0[0]) + 2 * u16::from(col1[0])) / 3) as u8,
            ((u16::from(col0[1]) + 2 * u16::from(col1[1])) / 3) as u8,
            ((u16::from(col0[2]) + 2 * u16::from(col1[2])) / 3) as u8,
            255,
        ];
        (c2, c3)
    } else {
        let c2 = [
            ((u16::from(col0[0]) + u16::from(col1[0])) / 2) as u8,
            ((u16::from(col0[1]) + u16::from(col1[1])) / 2) as u8,
            ((u16::from(col0[2]) + u16::from(col1[2])) / 2) as u8,
            255,
        ];
        (c2, [0, 0, 0, 0])
    };

    [col0, col1, col2, col3]
}

#[inline]
fn decode_dxt5_alpha_palette(a0: u8, a1: u8) -> [u8; 8] {
    let f0 = u16::from(a0);
    let f1 = u16::from(a1);
    if a0 > a1 {
        [
            a0,
            a1,
            ((6 * f0 + f1) / 7) as u8,
            ((5 * f0 + 2 * f1) / 7) as u8,
            ((4 * f0 + 3 * f1) / 7) as u8,
            ((3 * f0 + 4 * f1) / 7) as u8,
            ((2 * f0 + 5 * f1) / 7) as u8,
            ((f0 + 6 * f1) / 7) as u8,
        ]
    } else {
        [
            a0,
            a1,
            ((4 * f0 + f1) / 5) as u8,
            ((3 * f0 + 2 * f1) / 5) as u8,
            ((2 * f0 + 3 * f1) / 5) as u8,
            ((f0 + 4 * f1) / 5) as u8,
            0,
            255,
        ]
    }
}

#[inline]
fn yuv_to_rgb(y: u8, u: u8, v: u8) -> [u8; 3] {
    let c = i32::from(y) - 16;
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    let r = (298 * c + 409 * e + 128) >> 8;
    let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
    let b = (298 * c + 516 * d + 128) >> 8;
    [
        r.clamp(0, 255) as u8,
        g.clamp(0, 255) as u8,
        b.clamp(0, 255) as u8,
    ]
}

fn check_len(actual: usize, expected: usize) -> Result<(), TexDecodeError> {
    if actual < expected {
        Err(TexDecodeError::BufferTooSmall { expected, actual })
    } else {
        Ok(())
    }
}

fn check_swizzled_dims(width: u32, height: u32) -> Result<(), TexDecodeError> {
    if width == 0 || height == 0 || !width.is_power_of_two() || !height.is_power_of_two() {
        Err(TexDecodeError::InvalidDimensions { width, height })
    } else {
        Ok(())
    }
}

/// Decode an Xbox texture in `fmt` into tightly packed linear RGBA8 (`width * height * 4` bytes).
pub fn decode_xbox_texture_to_rgba8(
    src: &[u8],
    width: u32,
    height: u32,
    fmt: XboxTexFormat,
    palette_bgra: Option<&[[u8; 4]; 256]>,
) -> Result<Vec<u8>, TexDecodeError> {
    if width == 0 || height == 0 {
        return Err(TexDecodeError::InvalidDimensions { width, height });
    }

    let w = width as usize;
    let h = height as usize;
    let pixel_count = w * h;

    match fmt {
        XboxTexFormat::A8R8G8B8 => {
            check_swizzled_dims(width, height)?;
            let expected = pixel_count * 4;
            check_len(src.len(), expected)?;
            let mut linear = unswizzle_rect(src, width, height, 4);
            for px in linear.chunks_exact_mut(4) {
                px.swap(0, 2); // [B, G, R, A] -> [R, G, B, A]
            }
            Ok(linear)
        }
        XboxTexFormat::X8R8G8B8 => {
            check_swizzled_dims(width, height)?;
            let expected = pixel_count * 4;
            check_len(src.len(), expected)?;
            let mut linear = unswizzle_rect(src, width, height, 4);
            for px in linear.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 255;
            }
            Ok(linear)
        }
        XboxTexFormat::LinearA8R8G8B8 => {
            let expected = pixel_count * 4;
            check_len(src.len(), expected)?;
            let mut out = vec![0u8; expected];
            for (dst, spx) in out
                .chunks_exact_mut(4)
                .zip(src[..expected].chunks_exact(4))
            {
                let p = u32::from_ne_bytes([spx[0], spx[1], spx[2], spx[3]]);
                let sw = (p & 0xFF00_FF00) | ((p & 0x00FF_0000) >> 16) | ((p & 0x0000_00FF) << 16);
                dst.copy_from_slice(&sw.to_ne_bytes());
            }
            Ok(out)
        }
        XboxTexFormat::R5G6B5 => {
            check_swizzled_dims(width, height)?;
            let expected = pixel_count * 2;
            check_len(src.len(), expected)?;
            let linear = unswizzle_rect(src, width, height, 2);
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in linear.chunks_exact(2) {
                out.extend_from_slice(&decode_rgb565(u16::from_le_bytes([px[0], px[1]])));
            }
            Ok(out)
        }
        XboxTexFormat::LinearR5G6B5 => {
            let expected = pixel_count * 2;
            check_len(src.len(), expected)?;
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in src[..expected].chunks_exact(2) {
                out.extend_from_slice(&decode_rgb565(u16::from_le_bytes([px[0], px[1]])));
            }
            Ok(out)
        }
        XboxTexFormat::A1R5G5B5 => {
            check_swizzled_dims(width, height)?;
            let expected = pixel_count * 2;
            check_len(src.len(), expected)?;
            let linear = unswizzle_rect(src, width, height, 2);
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in linear.chunks_exact(2) {
                let c = u16::from_le_bytes([px[0], px[1]]);
                let a = if (c >> 15) != 0 { 255 } else { 0 };
                let r = expand_5_to_8(((c >> 10) & 0x1F) as u8);
                let g = expand_5_to_8(((c >> 5) & 0x1F) as u8);
                let b = expand_5_to_8((c & 0x1F) as u8);
                out.extend_from_slice(&[r, g, b, a]);
            }
            Ok(out)
        }
        XboxTexFormat::A4R4G4B4 => {
            check_swizzled_dims(width, height)?;
            let expected = pixel_count * 2;
            check_len(src.len(), expected)?;
            let linear = unswizzle_rect(src, width, height, 2);
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in linear.chunks_exact(2) {
                let c = u16::from_le_bytes([px[0], px[1]]);
                let a = expand_4_to_8(((c >> 12) & 0x0F) as u8);
                let r = expand_4_to_8(((c >> 8) & 0x0F) as u8);
                let g = expand_4_to_8(((c >> 4) & 0x0F) as u8);
                let b = expand_4_to_8((c & 0x0F) as u8);
                out.extend_from_slice(&[r, g, b, a]);
            }
            Ok(out)
        }
        XboxTexFormat::V8U8 => {
            check_swizzled_dims(width, height)?;
            check_len(src.len(), pixel_count * 2)?;
            let linear = unswizzle_rect(src, width, height, 2);
            let mut out = Vec::with_capacity(pixel_count * 4);
            for uv in linear.as_chunks::<2>().0 {
                // Store signed offsets in a filterable unsigned texture.
                out.extend_from_slice(&[uv[0] ^ 0x80, uv[1] ^ 0x80, 0, 255]);
            }
            Ok(out)
        }
        XboxTexFormat::P8 => {
            let palette = palette_bgra.ok_or(TexDecodeError::MissingPalette)?;
            check_swizzled_dims(width, height)?;
            check_len(src.len(), pixel_count)?;
            let indices = unswizzle_rect(src, width, height, 1);
            let mut out = Vec::with_capacity(pixel_count * 4);
            for idx in indices {
                let bgra = palette[idx as usize];
                out.extend_from_slice(&[bgra[2], bgra[1], bgra[0], bgra[3]]);
            }
            Ok(out)
        }
        XboxTexFormat::Dxt1 => {
            let bx = width.div_ceil(4) as usize;
            let by = height.div_ceil(4) as usize;
            let expected = bx * by * 8;
            check_len(src.len(), expected)?;

            let mut out = vec![0u8; pixel_count * 4];
            for block_y in 0..by {
                for block_x in 0..bx {
                    let off = (block_y * bx + block_x) * 8;
                    let block = &src[off..off + 8];
                    let palette = decode_dxt_color_block(block, false);
                    let codes = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);

                    for py in 0..4usize {
                        let y = block_y * 4 + py;
                        if y >= h {
                            continue;
                        }
                        for px in 0..4usize {
                            let x = block_x * 4 + px;
                            if x >= w {
                                continue;
                            }
                            let code = ((codes >> ((py * 4 + px) * 2)) & 0x3) as usize;
                            let dst = (y * w + x) * 4;
                            out[dst..dst + 4].copy_from_slice(&palette[code]);
                        }
                    }
                }
            }
            Ok(out)
        }
        XboxTexFormat::Dxt3 => {
            let bx = width.div_ceil(4) as usize;
            let by = height.div_ceil(4) as usize;
            let expected = bx * by * 16;
            check_len(src.len(), expected)?;

            let mut out = vec![0u8; pixel_count * 4];
            for block_y in 0..by {
                for block_x in 0..bx {
                    let off = (block_y * bx + block_x) * 16;
                    let alpha_bits = u64::from_le_bytes([
                        src[off],
                        src[off + 1],
                        src[off + 2],
                        src[off + 3],
                        src[off + 4],
                        src[off + 5],
                        src[off + 6],
                        src[off + 7],
                    ]);
                    let color_block = &src[off + 8..off + 16];
                    let palette = decode_dxt_color_block(color_block, true);
                    let codes = u32::from_le_bytes([
                        color_block[4],
                        color_block[5],
                        color_block[6],
                        color_block[7],
                    ]);

                    for py in 0..4usize {
                        let y = block_y * 4 + py;
                        if y >= h {
                            continue;
                        }
                        for px in 0..4usize {
                            let x = block_x * 4 + px;
                            if x >= w {
                                continue;
                            }
                            let texel = py * 4 + px;
                            let code = ((codes >> (texel * 2)) & 0x3) as usize;
                            let a4 = ((alpha_bits >> (texel * 4)) & 0xF) as u8;
                            let mut rgba = palette[code];
                            rgba[3] = expand_4_to_8(a4);
                            let dst = (y * w + x) * 4;
                            out[dst..dst + 4].copy_from_slice(&rgba);
                        }
                    }
                }
            }
            Ok(out)
        }
        XboxTexFormat::Dxt5 => {
            let bx = width.div_ceil(4) as usize;
            let by = height.div_ceil(4) as usize;
            let expected = bx * by * 16;
            check_len(src.len(), expected)?;

            let mut out = vec![0u8; pixel_count * 4];
            for block_y in 0..by {
                for block_x in 0..bx {
                    let off = (block_y * bx + block_x) * 16;
                    let a_pal = decode_dxt5_alpha_palette(src[off], src[off + 1]);
                    let alpha_codes = u64::from_le_bytes([
                        src[off + 2],
                        src[off + 3],
                        src[off + 4],
                        src[off + 5],
                        src[off + 6],
                        src[off + 7],
                        0,
                        0,
                    ]);
                    let color_block = &src[off + 8..off + 16];
                    let palette = decode_dxt_color_block(color_block, true);
                    let codes = u32::from_le_bytes([
                        color_block[4],
                        color_block[5],
                        color_block[6],
                        color_block[7],
                    ]);

                    for py in 0..4usize {
                        let y = block_y * 4 + py;
                        if y >= h {
                            continue;
                        }
                        for px in 0..4usize {
                            let x = block_x * 4 + px;
                            if x >= w {
                                continue;
                            }
                            let texel = py * 4 + px;
                            let code = ((codes >> (texel * 2)) & 0x3) as usize;
                            let a_idx = ((alpha_codes >> (texel * 3)) & 0x7) as usize;
                            let mut rgba = palette[code];
                            rgba[3] = a_pal[a_idx];
                            let dst = (y * w + x) * 4;
                            out[dst..dst + 4].copy_from_slice(&rgba);
                        }
                    }
                }
            }
            Ok(out)
        }
        XboxTexFormat::Yuy2 => {
            if !w.is_multiple_of(2) {
                return Err(TexDecodeError::InvalidDimensions { width, height });
            }
            let expected = pixel_count * 2;
            check_len(src.len(), expected)?;
            let mut out = Vec::with_capacity(pixel_count * 4);
            for macro_px in src[..expected].chunks_exact(4) {
                let y0 = macro_px[0];
                let u = macro_px[1];
                let y1 = macro_px[2];
                let v = macro_px[3];
                let c0 = yuv_to_rgb(y0, u, v);
                let c1 = yuv_to_rgb(y1, u, v);
                out.extend_from_slice(&[c0[0], c0[1], c0[2], 255]);
                out.extend_from_slice(&[c1[0], c1[1], c1[2], 255]);
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn morton_offset(x: u32, y: u32, width: u32, height: u32) -> usize {
        let mut offset = 0u32;
        let mut bit = 1u32;
        let mut out_bit = 1u32;
        while bit < width || bit < height {
            if bit < width {
                if (x & bit) != 0 {
                    offset |= out_bit;
                }
                out_bit <<= 1;
            }
            if bit < height {
                if (y & bit) != 0 {
                    offset |= out_bit;
                }
                out_bit <<= 1;
            }
            bit <<= 1;
        }
        offset as usize
    }

    #[test]
    fn unswizzles_non_square_xbox_textures_and_decodes_dxt1_and_p8() {
        // 8x2 4-bpp swizzled grid with distinct texel IDs (x + y*8).
        let (w, h) = (8u32, 2u32);
        let mut swizzled = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let id = x + y * w;
                let off = morton_offset(x, y, w, h) * 4;
                swizzled[off..off + 4].copy_from_slice(&id.to_le_bytes());
            }
        }
        let linear = unswizzle_rect(&swizzled, w, h, 4);
        for y in 0..h {
            for x in 0..w {
                let expected = x + y * w;
                let off = ((y * w + x) * 4) as usize;
                let actual = u32::from_le_bytes(linear[off..off + 4].try_into().unwrap());
                assert_eq!(actual, expected, "mismatch at ({x}, {y})");
            }
        }

        // Also check 8x2 mask bits explicitly: x -> 0,2,3 (0b1101), y -> 1 (0b0010).
        assert_eq!(generate_swizzle_masks(8, 2), (0b1101, 0b0010));

        // DXT1 4x4 4-color opaque mode (c0 > c1):
        // c0 = pure red (0xF800), c1 = pure blue (0x001F).
        // Row 0 uses indices 0, 1, 2, 3.
        let mut dxt1_block = [0u8; 8];
        dxt1_block[0..2].copy_from_slice(&0xF800u16.to_le_bytes());
        dxt1_block[2..4].copy_from_slice(&0x001Fu16.to_le_bytes());
        // codes: texel0=0, texel1=1, texel2=2, texel3=3 -> 0b11_10_01_00 = 0xE4
        dxt1_block[4..8].copy_from_slice(&0x0000_00E4u32.to_le_bytes());
        let decoded = decode_xbox_texture_to_rgba8(&dxt1_block, 4, 4, XboxTexFormat::Dxt1, None)
            .expect("dxt1 decode");
        assert_eq!(&decoded[0..4], &[255, 0, 0, 255]); // c0
        assert_eq!(&decoded[4..8], &[0, 0, 255, 255]); // c1
        assert_eq!(&decoded[8..12], &[170, 0, 85, 255]); // (2*c0 + c1)/3
        assert_eq!(&decoded[12..16], &[85, 0, 170, 255]); // (c0 + 2*c1)/3

        // P8 2x2 swizzled texture with palette lookup.
        let mut palette = [[0u8; 4]; 256];
        palette[1] = [10, 20, 30, 40]; // BGRA
        palette[2] = [50, 60, 70, 80];
        palette[3] = [90, 100, 110, 120];
        palette[4] = [130, 140, 150, 160];
        let p8_linear = [1u8, 2, 3, 4];
        let p8_swizzled = swizzle_rect(&p8_linear, 2, 2, 1);
        let p8_rgba =
            decode_xbox_texture_to_rgba8(&p8_swizzled, 2, 2, XboxTexFormat::P8, Some(&palette))
                .expect("p8 decode");
        assert_eq!(
            p8_rgba,
            vec![
                30, 20, 10, 40, //
                70, 60, 50, 80, //
                110, 100, 90, 120, //
                150, 140, 130, 160,
            ]
        );
    }

    #[test]
    fn unswizzles_4x8_tall_non_square_grid() {
        let (w, h) = (4u32, 8u32);
        assert_eq!(generate_swizzle_masks(4, 8), (0b00101, 0b11010));
        let mut linear_in = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let id = x + y * w;
                let off = ((y * w + x) * 4) as usize;
                linear_in[off..off + 4].copy_from_slice(&id.to_le_bytes());
            }
        }
        let swizzled = swizzle_rect(&linear_in, w, h, 4);
        let linear_out = unswizzle_rect(&swizzled, w, h, 4);
        assert_eq!(linear_out, linear_in);
    }

    #[test]
    fn decodes_a8r8g8b8_and_x8r8g8b8_bgra_to_rgba() {
        let linear = [10u8, 20, 30, 40, 50, 60, 70, 80];
        let swizzled = swizzle_rect(&linear, 2, 1, 4);
        let a8 = decode_xbox_texture_to_rgba8(&swizzled, 2, 1, XboxTexFormat::A8R8G8B8, None)
            .expect("a8r8g8b8");
        assert_eq!(a8, vec![30, 20, 10, 40, 70, 60, 50, 80]);

        let x8 = decode_xbox_texture_to_rgba8(&swizzled, 2, 1, XboxTexFormat::X8R8G8B8, None)
            .expect("x8r8g8b8");
        assert_eq!(x8, vec![30, 20, 10, 255, 70, 60, 50, 255]);
    }

    #[test]
    fn p8_without_palette_returns_missing_palette() {
        let err = decode_xbox_texture_to_rgba8(&[0; 4], 2, 2, XboxTexFormat::P8, None)
            .expect_err("must require palette");
        assert_eq!(err, TexDecodeError::MissingPalette);
    }

    #[test]
    fn decodes_dxt1_three_color_transparent_mode_and_partial_edge() {
        // c0 <= c1 triggers 3-color + transparent mode (index 3 = [0, 0, 0, 0]).
        let mut block = [0u8; 8];
        block[0..2].copy_from_slice(&0x001Fu16.to_le_bytes()); // blue
        block[2..4].copy_from_slice(&0xF800u16.to_le_bytes()); // red (c0 < c1)
        // texel0=0 (blue), texel1=2 (halfway), texel2=3 (transparent)
        block[4..8].copy_from_slice(&0b00_11_10_00u32.to_le_bytes());
        let decoded = decode_xbox_texture_to_rgba8(&block, 3, 1, XboxTexFormat::Dxt1, None)
            .expect("dxt1 3-color");
        assert_eq!(decoded.len(), 3 * 1 * 4);
        assert_eq!(&decoded[0..4], &[0, 0, 255, 255]);
        assert_eq!(&decoded[4..8], &[127, 0, 127, 255]);
        assert_eq!(&decoded[8..12], &[0, 0, 0, 0]);
    }

    #[test]
    fn decodes_dxt3_explicit_alpha_and_color() {
        let mut block = [0u8; 16];
        // First 4 texels alpha nibbles: 0x0, 0x5, 0xA, 0xF -> [0, 85, 170, 255].
        block[0..2].copy_from_slice(&0xFA50u16.to_le_bytes());
        // Color block: c0 = white (0xFFFF), c1 = black (0x0000), all index 0.
        block[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let decoded = decode_xbox_texture_to_rgba8(&block, 4, 4, XboxTexFormat::Dxt3, None)
            .expect("dxt3 decode");
        assert_eq!(&decoded[0..4], &[255, 255, 255, 0]);
        assert_eq!(&decoded[4..8], &[255, 255, 255, 85]);
        assert_eq!(&decoded[8..12], &[255, 255, 255, 170]);
        assert_eq!(&decoded[12..16], &[255, 255, 255, 255]);
    }

    #[test]
    fn decodes_dxt5_interpolated_alpha_and_color() {
        let mut block = [0u8; 16];
        // a0 = 255, a1 = 0 (8-step mode).
        block[0] = 255;
        block[1] = 0;
        // Alpha codes: texel0=0 (255), texel1=1 (0), texel2=2 ((6*255)/7=218).
        let alpha_codes: u64 = 0 | (1 << 3) | (2 << 6);
        block[2..8].copy_from_slice(&alpha_codes.to_le_bytes()[..6]);
        // Color block: c0 = white, c1 = black, all index 0.
        block[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let decoded = decode_xbox_texture_to_rgba8(&block, 4, 4, XboxTexFormat::Dxt5, None)
            .expect("dxt5 decode");
        assert_eq!(&decoded[0..4], &[255, 255, 255, 255]);
        assert_eq!(&decoded[4..8], &[255, 255, 255, 0]);
        assert_eq!(&decoded[8..12], &[255, 255, 255, 218]);
    }
}
