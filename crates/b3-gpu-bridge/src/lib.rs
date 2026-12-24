//! b3-gpu-bridge — Xbox NV2A texture decoding, register combiners, and vsh 1.1 shader translation.

pub mod combiners;
pub mod encoder;
pub mod fixed_func;
pub mod texture;
pub mod vsh11;

pub use combiners::{CombinerStage, CombinerState, build_fragment_wgsl};
pub use encoder::{
    GpuBridge, GuestTextureKey, Im2dVertex, RenderStateKey, XboxPrimitiveType,
    convert_topology_to_triangles,
};
pub use fixed_func::{FixedFuncVertexKey, build_fixed_vertex_wgsl};
pub use texture::{
    TexDecodeError, XboxTexFormat, decode_xbox_texture_to_rgba8, swizzle_rect, unswizzle_rect,
};
pub use vsh11::{MAX_VSH11_INSTRUCTIONS, VshTranslateError, translate_xbox_vsh11_to_wgsl};
