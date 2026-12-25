//! Cross-platform GPU abstraction types and [`GpuDevice`] trait.

/// Opaque handle to a GPU texture resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureId(pub u64);

/// A single drawable layer of a 2D or cube texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorTarget {
    pub texture: TextureId,
    pub layer: u32,
}

/// Opaque handle to a GPU buffer resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BufferId(pub u64);

/// Opaque handle to a compiled shader module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShaderId(pub u64);

/// Opaque handle to a graphics pipeline object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PipelineId(pub u64);

/// Opaque handle to a render target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RenderTargetId(pub u64);

/// Target shader bytecode/source format supported by the active backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShaderFormatCap {
    SpirV,
    Msl,
}

/// Programmable shader stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Vertex,
    Fragment,
}

/// Supported texture pixel formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureFormat {
    Rgba8Unorm,
    /// Sampleable color attachment in the same format as the presentation surface.
    DisplayColor,
    /// Six color layers in +X, -X, +Y, -Y, +Z, -Z order.
    DisplayCube,
    Bc1RgbaUnorm,
    Bc2RgbaUnorm,
    Bc3RgbaUnorm,
    Depth24PlusStencil8,
}

/// Depth/stencil comparison operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareOp {
    Never,
    Less,
    Equal,
    LessEqual,
    Greater,
    NotEqual,
    GreaterEqual,
    Always,
}

/// Color/alpha blending factor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendFactor {
    Zero,
    One,
    SrcColor,
    OneMinusSrcColor,
    SrcAlpha,
    OneMinusSrcAlpha,
    DstAlpha,
    OneMinusDstAlpha,
    DstColor,
    OneMinusDstColor,
}

/// Triangle face culling mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CullMode {
    None,
    Front,
    Back,
}

/// Primitive assembly topology.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrimitiveTopology {
    PointList,
    LineList,
    LineStrip,
    TriangleList,
    TriangleStrip,
}

/// Vertex attribute element format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VertexFormat {
    Float2,
    Float3,
    Float4,
    Unorm8x4,
    Uint,
}

/// Description of a single vertex attribute within a vertex buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VertexAttribute {
    pub location: u32,
    pub offset: u32,
    pub format: VertexFormat,
}

/// Vertex buffer layout description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VertexLayout {
    pub stride: u32,
    pub attributes: Vec<VertexAttribute>,
}

/// Description used to allocate a texture resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureDesc {
    pub width: u32,
    pub height: u32,
    pub format: TextureFormat,
    pub mip_levels: u32,
}

/// Description used to create a graphics pipeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelineDesc {
    pub vertex_shader: ShaderId,
    pub fragment_shader: ShaderId,
    pub layout: VertexLayout,
    pub topology: PrimitiveTopology,
    pub cull: CullMode,
    pub depth_test: bool,
    pub depth_write: bool,
    pub depth_op: CompareOp,
    pub blend_enabled: bool,
    pub src_blend: BlendFactor,
    pub dst_blend: BlendFactor,
}

/// Sampling is per texture stage and can change without rebuilding a pipeline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AddressMode {
    #[default]
    Repeat,
    Mirror,
    Clamp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MipFilter {
    #[default]
    Disabled,
    Nearest,
    Linear,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SamplerDesc {
    pub address: [AddressMode; 3],
    pub linear_min: bool,
    pub linear_mag: bool,
    pub mip_filter: MipFilter,
    pub max_anisotropy: u8,
    pub lod_bias_bits: u32,
}

/// Parameters for a single draw command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawCall {
    pub pipeline: PipelineId,
    pub vertex_buffer: BufferId,
    pub index_buffer: Option<BufferId>,
    pub textures: Vec<TextureId>,
    pub samplers: Vec<SamplerDesc>,
    pub uniform_bytes: Vec<u8>,
    pub vertex_count: u32,
    pub index_count: u32,
    pub first_vertex: u32,
    pub first_index: u32,
}

/// Backend-agnostic GPU device interface.
pub trait GpuDevice: Send {
    fn shader_format_cap(&self) -> ShaderFormatCap;
    fn create_texture(&mut self, desc: TextureDesc) -> TextureId;
    fn upload_texture_data(&mut self, id: TextureId, mip_level: u32, data: &[u8]);
    fn destroy_texture(&mut self, id: TextureId);
    fn create_buffer(&mut self, size: usize) -> BufferId;
    fn upload_buffer_data(&mut self, id: BufferId, offset: usize, data: &[u8]);
    fn destroy_buffer(&mut self, id: BufferId);
    fn create_shader_wgsl(&mut self, stage: ShaderStage, wgsl_source: &str) -> ShaderId;
    fn create_pipeline(&mut self, desc: PipelineDesc) -> PipelineId;
    /// Select a sampleable color attachment, or the presentation surface for `None`.
    fn set_render_target(&mut self, target: Option<ColorTarget>) {
        assert!(
            target.is_none(),
            "backend only supports the presentation surface"
        );
    }
    fn clear_color(&mut self, rgba: [f32; 4]);
    fn clear_depth_stencil(&mut self, depth: f32, stencil: u8);
    fn set_viewport(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        min_depth: f32,
        max_depth: f32,
    );
    fn set_scissor(&mut self, x: i32, y: i32, width: u32, height: u32);
    fn draw(&mut self, call: &DrawCall);
    fn present(&mut self);
}
