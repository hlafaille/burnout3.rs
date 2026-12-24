//! RenderWare 3.6 Xbox native texture dictionary (`rwID_TEXTURENATIVE = 0x0015`) parser & shims.

use std::fmt;
use std::sync::{Arc, Mutex};

use b3_gpu_bridge::texture::{TexDecodeError, XboxTexFormat, decode_xbox_texture_to_rgba8};
use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

use super::xbraster::{XboxRasterExt, XboxRasterTable, mirror_raster_to_guest};

/// RenderWare chunk ID for `rwID_STRUCT`.
pub const RW_ID_STRUCT: u32 = 0x0001;
/// RenderWare chunk ID for `rwID_TEXTURENATIVE`.
pub const RW_ID_TEXTURENATIVE: u32 = 0x0015;
/// RenderWare chunk ID for `rwID_TEXDICTIONARY`.
pub const RW_ID_TEXDICTIONARY: u32 = 0x0016;
/// RenderWare platform identifier for Xbox.
pub const RW_PLATFORM_ID_XBOX: u32 = 5;

/// Canonical Xbox D3D8 format codes appearing in RenderWare native textures.
pub const D3DFMT_A1R5G5B5: u32 = 0x03;
pub const D3DFMT_A4R4G4B4: u32 = 0x04;
pub const D3DFMT_R5G6B5: u32 = 0x05;
pub const D3DFMT_A8R8G8B8: u32 = 0x06;
pub const D3DFMT_X8R8G8B8: u32 = 0x07;
pub const D3DFMT_P8: u32 = 0x0B;
pub const D3DFMT_DXT1: u32 = 0x0C;
pub const D3DFMT_DXT3: u32 = 0x0E;
pub const D3DFMT_DXT5: u32 = 0x0F;
pub const D3DFMT_LIN_R5G6B5: u32 = 0x11;
pub const D3DFMT_LIN_A8R8G8B8: u32 = 0x12;
pub const D3DFMT_YUY2: u32 = 0x24;

/// Size of the fixed header inside an Xbox `rwID_TEXTURENATIVE` struct payload.
pub const XBOX_NATIVE_TEX_HEADER_SIZE: usize = 0x60;

/// Errors returned while parsing an Xbox native texture chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TxdError {
    UnexpectedEof { needed: usize, available: usize },
    InvalidChunkId { expected: u32, found: u32 },
    UnsupportedPlatform { expected: u32, found: u32 },
    UnsupportedFormat { d3d_format: u32 },
    InvalidDimensions { width: u32, height: u32 },
    MissingPalette,
}

impl fmt::Display for TxdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof { needed, available } => {
                write!(f, "unexpected EOF: needed {needed} bytes, have {available}")
            }
            Self::InvalidChunkId { expected, found } => {
                write!(f, "invalid RW chunk ID: expected {expected:#x}, found {found:#x}")
            }
            Self::UnsupportedPlatform { expected, found } => {
                write!(f, "unsupported RW platform ID: expected {expected}, found {found}")
            }
            Self::UnsupportedFormat { d3d_format } => {
                write!(f, "unsupported Xbox D3DFORMAT: {d3d_format:#x}")
            }
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid texture dimensions: {width}x{height}")
            }
            Self::MissingPalette => write!(f, "P8 texture chunk is missing its 256-entry palette"),
        }
    }
}

impl std::error::Error for TxdError {}

/// Maps an Xbox D3D8 format code (or ASCII FourCC `'DXT1'`/`'DXT3'`/`'DXT5'`) to [`XboxTexFormat`].
pub fn d3dformat_to_xbox_tex_format(d3d_format: u32) -> Result<XboxTexFormat, TxdError> {
    match d3d_format {
        D3DFMT_A8R8G8B8 => Ok(XboxTexFormat::A8R8G8B8),
        D3DFMT_X8R8G8B8 => Ok(XboxTexFormat::X8R8G8B8),
        D3DFMT_R5G6B5 => Ok(XboxTexFormat::R5G6B5),
        D3DFMT_A1R5G5B5 => Ok(XboxTexFormat::A1R5G5B5),
        D3DFMT_A4R4G4B4 => Ok(XboxTexFormat::A4R4G4B4),
        D3DFMT_P8 => Ok(XboxTexFormat::P8),
        D3DFMT_DXT1 | 0x3154_5844 => Ok(XboxTexFormat::Dxt1),
        D3DFMT_DXT3 | 0x3354_5844 => Ok(XboxTexFormat::Dxt3),
        D3DFMT_DXT5 | 0x3554_5844 => Ok(XboxTexFormat::Dxt5),
        D3DFMT_LIN_A8R8G8B8 => Ok(XboxTexFormat::LinearA8R8G8B8),
        D3DFMT_LIN_R5G6B5 => Ok(XboxTexFormat::LinearR5G6B5),
        D3DFMT_YUY2 | 0x3259_5559 => Ok(XboxTexFormat::Yuy2),
        _ => Err(TxdError::UnsupportedFormat { d3d_format }),
    }
}

/// Computes the byte size of the base mip level for the given dimensions and format.
pub fn compute_base_mip_size(width: u32, height: u32, fmt: XboxTexFormat) -> usize {
    let w = width as usize;
    let h = height as usize;
    match fmt {
        XboxTexFormat::Dxt1 => ((w + 3) / 4) * ((h + 3) / 4) * 8,
        XboxTexFormat::Dxt3 | XboxTexFormat::Dxt5 => ((w + 3) / 4) * ((h + 3) / 4) * 16,
        XboxTexFormat::A8R8G8B8
        | XboxTexFormat::X8R8G8B8
        | XboxTexFormat::LinearA8R8G8B8 => w * h * 4,
        XboxTexFormat::R5G6B5
        | XboxTexFormat::A1R5G5B5
        | XboxTexFormat::A4R4G4B4
        | XboxTexFormat::LinearR5G6B5
        | XboxTexFormat::Yuy2 => w * h * 2,
        XboxTexFormat::P8 => w * h,
    }
}

/// Parsed Xbox RenderWare native texture (`rwID_TEXTURENATIVE`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedXboxTexture {
    pub name: String,
    pub mask: String,
    pub filter_addressing: u32,
    pub raster_format: u32,
    pub d3d_format: u32,
    pub tex_format: XboxTexFormat,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_count: u32,
    pub has_alpha: bool,
    pub cube_texture: bool,
    pub raster_type: u8,
    pub palette_bgra: Option<[[u8; 4]; 256]>,
    pub data: Vec<u8>,
    pub base_mip_size: usize,
}

impl ParsedXboxTexture {
    /// Returns the RenderWare filter mode byte (`filter_addressing & 0xFF`).
    pub fn filter_mode(&self) -> u8 {
        (self.filter_addressing & 0xFF) as u8
    }

    /// Returns the U addressing mode nibble (`(filter_addressing >> 8) & 0x0F`).
    pub fn address_u(&self) -> u8 {
        ((self.filter_addressing >> 8) & 0x0F) as u8
    }

    /// Returns the V addressing mode nibble (`(filter_addressing >> 12) & 0x0F`).
    pub fn address_v(&self) -> u8 {
        ((self.filter_addressing >> 12) & 0x0F) as u8
    }

    /// Returns the raw pixel slice for the base mip level.
    pub fn base_mip_bytes(&self) -> &[u8] {
        let len = self.base_mip_size.min(self.data.len());
        &self.data[..len]
    }

    /// Decodes the base mip level into tightly packed linear RGBA8.
    pub fn decode_base_mip_rgba8(&self) -> Result<Vec<u8>, TexDecodeError> {
        decode_xbox_texture_to_rgba8(
            self.base_mip_bytes(),
            self.width,
            self.height,
            self.tex_format,
            self.palette_bgra.as_ref(),
        )
    }
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, TxdError> {
    let end = offset + 2;
    if bytes.len() < end {
        return Err(TxdError::UnexpectedEof {
            needed: end,
            available: bytes.len(),
        });
    }
    Ok(u16::from_le_bytes([bytes[offset], bytes[offset + 1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, TxdError> {
    let end = offset + 4;
    if bytes.len() < end {
        return Err(TxdError::UnexpectedEof {
            needed: end,
            available: bytes.len(),
        });
    }
    Ok(u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ]))
}

fn read_fixed_cstr(bytes: &[u8], offset: usize, max_len: usize) -> Result<String, TxdError> {
    let end = offset + max_len;
    if bytes.len() < end {
        return Err(TxdError::UnexpectedEof {
            needed: end,
            available: bytes.len(),
        });
    }
    let slice = &bytes[offset..end];
    let nul = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    Ok(String::from_utf8_lossy(&slice[..nul]).into_owned())
}

/// Parses an Xbox native texture (`rwID_TEXTURENATIVE = 0x0015`, platform ID `5`).
///
/// Accepts either:
/// - a full `rwID_TEXTURENATIVE` chunk wrapping an `rwID_STRUCT` chunk,
/// - a bare `rwID_STRUCT` chunk, or
/// - the raw struct payload beginning with `platform_id = 5`.
pub fn read_xbox_native_texture(bytes: &[u8]) -> Result<ParsedXboxTexture, TxdError> {
    let mut cursor = 0usize;
    if bytes.len() >= 12 {
        let first_id = read_u32_le(bytes, 0)?;
        if first_id == RW_ID_TEXTURENATIVE {
            cursor = 12;
            let inner_id = read_u32_le(bytes, cursor)?;
            if inner_id != RW_ID_STRUCT {
                return Err(TxdError::InvalidChunkId {
                    expected: RW_ID_STRUCT,
                    found: inner_id,
                });
            }
            cursor += 12;
        } else if first_id == RW_ID_STRUCT {
            cursor = 12;
        }
    }

    let payload = if cursor <= bytes.len() {
        &bytes[cursor..]
    } else {
        return Err(TxdError::UnexpectedEof {
            needed: cursor,
            available: bytes.len(),
        });
    };

    if payload.len() < XBOX_NATIVE_TEX_HEADER_SIZE {
        return Err(TxdError::UnexpectedEof {
            needed: XBOX_NATIVE_TEX_HEADER_SIZE,
            available: payload.len(),
        });
    }

    let platform_id = read_u32_le(payload, 0x00)?;
    if platform_id != RW_PLATFORM_ID_XBOX {
        return Err(TxdError::UnsupportedPlatform {
            expected: RW_PLATFORM_ID_XBOX,
            found: platform_id,
        });
    }

    let filter_addressing = read_u32_le(payload, 0x04)?;
    let name = read_fixed_cstr(payload, 0x08, 32)?;
    let mask = read_fixed_cstr(payload, 0x28, 32)?;
    let raster_format = read_u32_le(payload, 0x48)?;
    let has_alpha = (read_u32_le(payload, 0x4C)? & 0x01) != 0;
    let width = u32::from(read_u16_le(payload, 0x50)?);
    let height = u32::from(read_u16_le(payload, 0x52)?);
    let depth = u32::from(payload[0x54]);
    let mip_count = u32::from(payload[0x55].max(1));
    let raster_type = payload[0x56];
    let cube_texture = (payload[0x57] & 0x02) != 0;
    let d3d_format = read_u32_le(payload, 0x58)?;
    let data_size = read_u32_le(payload, 0x5C)? as usize;

    if width == 0 || height == 0 {
        return Err(TxdError::InvalidDimensions { width, height });
    }

    let tex_format = d3dformat_to_xbox_tex_format(d3d_format)?;
    let mut data_offset = XBOX_NATIVE_TEX_HEADER_SIZE;

    let palette_bgra = if tex_format == XboxTexFormat::P8 {
        let pal_size = 256 * 4;
        if payload.len() < data_offset + pal_size {
            return Err(TxdError::MissingPalette);
        }
        let mut pal = [[0u8; 4]; 256];
        for (i, entry) in pal.iter_mut().enumerate() {
            let base = data_offset + i * 4;
            entry.copy_from_slice(&payload[base..base + 4]);
        }
        data_offset += pal_size;
        Some(pal)
    } else {
        None
    };

    if payload.len() < data_offset + data_size {
        return Err(TxdError::UnexpectedEof {
            needed: data_offset + data_size,
            available: payload.len(),
        });
    }

    let raw_data = payload[data_offset..data_offset + data_size].to_vec();
    let base_mip_size = compute_base_mip_size(width, height, tex_format);

    Ok(ParsedXboxTexture {
        name,
        mask,
        filter_addressing,
        raster_format,
        d3d_format,
        tex_format,
        width,
        height,
        depth,
        mip_count,
        has_alpha,
        cube_texture,
        raster_type,
        palette_bgra,
        data: raw_data,
        base_mip_size,
    })
}

/// Builds a synthetic `rwID_TEXTURENATIVE` (0x0015) Xbox chunk matching [`read_xbox_native_texture`].
#[allow(clippy::too_many_arguments)]
pub fn build_xbox_native_texture_chunk(
    name: &str,
    mask: &str,
    filter_addressing: u32,
    d3d_format: u32,
    width: u16,
    height: u16,
    depth: u8,
    mip_count: u8,
    has_alpha: bool,
    palette_bgra: Option<&[[u8; 4]; 256]>,
    pixel_data: &[u8],
) -> Vec<u8> {
    let pal_len = if palette_bgra.is_some() { 256 * 4 } else { 0 };
    let struct_size = XBOX_NATIVE_TEX_HEADER_SIZE + pal_len + pixel_data.len();
    let outer_size = 12 + struct_size;
    let mut out = Vec::with_capacity(12 + outer_size);

    // Outer rwID_TEXTURENATIVE chunk header
    out.extend_from_slice(&RW_ID_TEXTURENATIVE.to_le_bytes());
    out.extend_from_slice(&(outer_size as u32).to_le_bytes());
    out.extend_from_slice(&0x1803_FFFFu32.to_le_bytes()); // RW 3.6 lib ID

    // Inner rwID_STRUCT chunk header
    out.extend_from_slice(&RW_ID_STRUCT.to_le_bytes());
    out.extend_from_slice(&(struct_size as u32).to_le_bytes());
    out.extend_from_slice(&0x1803_FFFFu32.to_le_bytes());

    // Struct payload header (0x60 bytes)
    out.extend_from_slice(&RW_PLATFORM_ID_XBOX.to_le_bytes());
    out.extend_from_slice(&filter_addressing.to_le_bytes());

    let mut name_buf = [0u8; 32];
    let nb = name.as_bytes();
    let nlen = nb.len().min(31);
    name_buf[..nlen].copy_from_slice(&nb[..nlen]);
    out.extend_from_slice(&name_buf);

    let mut mask_buf = [0u8; 32];
    let mb = mask.as_bytes();
    let mlen = mb.len().min(31);
    mask_buf[..mlen].copy_from_slice(&mb[..mlen]);
    out.extend_from_slice(&mask_buf);

    out.extend_from_slice(&0u32.to_le_bytes()); // raster_format
    out.extend_from_slice(&u32::from(has_alpha).to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.push(depth);
    out.push(mip_count.max(1));
    out.push(0x04); // rwRASTERTYPETEXTURE
    out.push(0x00); // flags
    out.extend_from_slice(&d3d_format.to_le_bytes());
    out.extend_from_slice(&(pixel_data.len() as u32).to_le_bytes());

    if let Some(pal) = palette_bgra {
        for entry in pal {
            out.extend_from_slice(entry);
        }
    }
    out.extend_from_slice(pixel_data);
    out
}

/// Computes the serialized chunk size of a tracked raster for `NativeTextureGetSize`.
pub fn native_texture_chunk_size(ext: &XboxRasterExt) -> u32 {
    let pal = if ext.palette_bgra.is_some() { 1024 } else { 0 };
    (12 + 12 + XBOX_NATIVE_TEX_HEADER_SIZE + pal + ext.pixels.len()) as u32
}

/// Registers `rw::driver_xbox::NativeTextureRead` and `rw::driver_xbox::NativeTextureGetSize`.
pub fn register(table: &mut DispatchTable, rasters: Arc<Mutex<XboxRasterTable>>) {
    // NativeTextureRead(stream_ptr, stream_len, out_raster_va) -> 1/0
    let read_rasters = Arc::clone(&rasters);
    table.register_native_symbol(
        "rw::driver_xbox::NativeTextureRead",
        Arc::new(move |ctx, mem, _table| {
            let stream_ptr = read_stack_arg(ctx, mem, 0)?;
            let stream_len = read_stack_arg(ctx, mem, 1)? as usize;
            let out_raster_va = read_stack_arg(ctx, mem, 2)?;
            if stream_ptr == 0 || stream_len == 0 || out_raster_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }

            let mut buf = vec![0u8; stream_len];
            mem.read_bytes(stream_ptr, &mut buf)?;
            let Ok(parsed) = read_xbox_native_texture(&buf) else {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            };

            let mut ext = XboxRasterExt::new(
                parsed.width,
                parsed.height,
                parsed.depth,
                parsed.raster_format,
                u32::from(parsed.raster_type),
            );
            ext.tex_format = parsed.tex_format;
            ext.pixels = parsed.data;
            ext.palette_bgra = parsed.palette_bgra;
            ext.dirty = true;
            mirror_raster_to_guest(mem, out_raster_va, &ext)?;

            read_rasters
                .lock()
                .expect("XboxRasterTable mutex poisoned")
                .insert(out_raster_va, ext);
            return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            Ok(())
        }),
    );

    // NativeTextureGetSize(raster_va, out_size_ptr) -> 1/0
    table.register_native_symbol(
        "rw::driver_xbox::NativeTextureGetSize",
        Arc::new(move |ctx, mem, _table| {
            let raster_va = read_stack_arg(ctx, mem, 0)?;
            let out_size_ptr = read_stack_arg(ctx, mem, 1)?;
            let size = rasters
                .lock()
                .expect("XboxRasterTable mutex poisoned")
                .get(raster_va)
                .map(native_texture_chunk_size);
            match size {
                Some(sz) => {
                    if out_size_ptr != 0 {
                        mem.write_u32(out_size_ptr, sz)?;
                    }
                    return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
                }
                None => {
                    return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                }
            }
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xbox_native_dxt1_texture_chunk() {
        // 4x4 solid red DXT1 block: c0=0xF800 (pure red), c1=0x0000, all indices 0.
        let mut block = [0u8; 8];
        block[0..2].copy_from_slice(&0xF800u16.to_le_bytes());
        let chunk = build_xbox_native_texture_chunk(
            "menu_bg",
            "",
            0x1102,
            D3DFMT_DXT1,
            4,
            4,
            16,
            1,
            false,
            None,
            &block,
        );

        let tex = read_xbox_native_texture(&chunk).expect("valid xbox native txd chunk");
        assert_eq!(tex.name, "menu_bg");
        assert_eq!(tex.width, 4);
        assert_eq!(tex.height, 4);
        assert_eq!(tex.mip_count, 1);
        assert_eq!(tex.tex_format, XboxTexFormat::Dxt1);
        assert_eq!(tex.filter_mode(), 0x02);
        assert_eq!(tex.address_u(), 0x01);
        assert_eq!(tex.address_v(), 0x01);

        let rgba = tex.decode_base_mip_rgba8().expect("dxt1 decode");
        assert_eq!(rgba.len(), 4 * 4 * 4);
        assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn rejects_wrong_platform_id() {
        let mut chunk = build_xbox_native_texture_chunk(
            "bad",
            "",
            0,
            D3DFMT_A8R8G8B8,
            1,
            1,
            32,
            1,
            true,
            None,
            &[0, 0, 0, 255],
        );
        // Overwrite platform_id (at offset 24) with PC platform ID 8.
        chunk[24..28].copy_from_slice(&8u32.to_le_bytes());
        let err = read_xbox_native_texture(&chunk).unwrap_err();
        assert_eq!(
            err,
            TxdError::UnsupportedPlatform {
                expected: RW_PLATFORM_ID_XBOX,
                found: 8
            }
        );
    }
}
