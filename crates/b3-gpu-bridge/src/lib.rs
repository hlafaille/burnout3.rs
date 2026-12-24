//! b3-gpu-bridge — Xbox NV2A texture decoding and GPU bridge utilities.

pub mod texture;

pub use texture::{
    TexDecodeError, XboxTexFormat, decode_xbox_texture_to_rgba8, swizzle_rect, unswizzle_rect,
};
