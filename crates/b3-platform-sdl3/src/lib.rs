//! `b3-platform-sdl3` — SDL3-backed implementation of the platform traits.

pub mod shader_compiler;

pub use shader_compiler::{
    CompiledShaderArtifact, NagaShaderCompiler, ShaderCompileError, ShaderReflection,
};
