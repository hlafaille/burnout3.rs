//! Pure-Rust WGSL → MSL / SPIR-V runtime shader compiler backed by `naga`.
//!
//! No OS-specific conditional compilation or platform graphics crates are used here;
//! target selection is driven purely by [`ShaderFormatCap`].

use std::collections::HashMap;
use std::fmt;

use b3_platform::gpu::{ShaderFormatCap, ShaderStage};
use naga::valid::{Capabilities, ValidationFlags, Validator};
use naga::{AddressSpace, ImageClass, TypeInner};

/// Compiled shader artifact ready for upload to a platform GPU backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompiledShaderArtifact {
    /// SPIR-V binary words (first word is magic `0x0723_0203`).
    SpirV(Vec<u32>),
    /// Metal Shading Language source code and resolved entry point name.
    Msl { source: String, entry_point: String },
}

/// Reflected resource binding counts matching SDL3 GPU shader creation metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShaderReflection {
    pub num_samplers: u32,
    pub num_uniform_buffers: u32,
    pub num_storage_buffers: u32,
    pub num_storage_textures: u32,
}

/// Error returned when WGSL parsing, validation, or backend translation fails.
#[derive(Clone, Debug)]
pub struct ShaderCompileError(pub String);

impl fmt::Display for ShaderCompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ShaderCompileError {}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    wgsl_hash: u64,
    stage: ShaderStage,
    entry: String,
    target: ShaderFormatCap,
}

/// Pure-Rust `naga`-based WGSL compiler with FNV-1a content-hash caching.
#[derive(Debug, Default)]
pub struct NagaShaderCompiler {
    cache: HashMap<CacheKey, (CompiledShaderArtifact, ShaderReflection)>,
}

impl NagaShaderCompiler {
    /// Creates a new compiler with an empty artifact cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of cached compiled shader artifacts.
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// Parses, validates, and compiles `wgsl` for the requested `stage`, `entry`, and `target`.
    ///
    /// Results are cached by FNV-1a 64-bit hash of `wgsl` combined with `(stage, entry, target)`.
    pub fn compile_wgsl(
        &mut self,
        wgsl: &str,
        stage: ShaderStage,
        entry: &str,
        target: ShaderFormatCap,
    ) -> Result<CompiledShaderArtifact, ShaderCompileError> {
        self.compile_with_reflection(wgsl, stage, entry, target)
            .map(|(artifact, _)| artifact.clone())
    }

    /// SDL needs the resource counts at shader creation. Keep them next to
    /// the artifact to parse and validate each new module only once.
    pub(crate) fn compile_with_reflection(
        &mut self,
        wgsl: &str,
        stage: ShaderStage,
        entry: &str,
        target: ShaderFormatCap,
    ) -> Result<&(CompiledShaderArtifact, ShaderReflection), ShaderCompileError> {
        use std::collections::hash_map::Entry;
        let key = CacheKey {
            wgsl_hash: fnv1a_64(wgsl.as_bytes()),
            stage,
            entry: entry.to_owned(),
            target,
        };

        let vacant = match self.cache.entry(key) {
            Entry::Occupied(cached) => return Ok(cached.into_mut()),
            Entry::Vacant(vacant) => vacant,
        };

        let module = parse_wgsl(wgsl)?;
        let info = validate_module(&module)?;
        let naga_stage = to_naga_stage(stage);
        let bindings = sdl_bindings(&module, stage)?;

        let artifact = match target {
            ShaderFormatCap::SpirV => {
                let mut options = naga::back::spv::Options {
                    binding_map: bindings.spv,
                    fake_missing_bindings: false,
                    ..Default::default()
                };
                // SDL already handles the backend's viewport orientation.
                options
                    .flags
                    .remove(naga::back::spv::WriterFlags::ADJUST_COORDINATE_SPACE);
                let pipeline_options = naga::back::spv::PipelineOptions {
                    shader_stage: naga_stage,
                    entry_point: entry.to_owned(),
                };
                let words = naga::back::spv::write_vec(
                    &module,
                    &info,
                    &options,
                    Some(&pipeline_options),
                )
                .map_err(|err| ShaderCompileError(format!("SPIR-V backend error: {err}")))?;
                CompiledShaderArtifact::SpirV(words)
            }
            ShaderFormatCap::Msl => {
                let mut options = naga::back::msl::Options {
                    lang_version: (2, 1),
                    fake_missing_bindings: false,
                    ..naga::back::msl::Options::default()
                };
                options
                    .per_entry_point_map
                    .insert(entry.to_owned(), bindings.msl);
                let pipeline_options = naga::back::msl::PipelineOptions {
                    entry_point: Some((naga_stage, entry.to_owned())),
                    ..naga::back::msl::PipelineOptions::default()
                };
                let (source, translation_info) =
                    naga::back::msl::write_string(&module, &info, &options, &pipeline_options)
                        .map_err(|err| ShaderCompileError(format!("MSL backend error: {err}")))?;

                // PipelineOptions selects a single entry even in a multi-stage module.
                let resolved_entry = translation_info
                    .entry_point_names
                    .first()
                    .ok_or_else(|| ShaderCompileError(format!("missing MSL entry point {entry}")))?
                    .as_ref()
                    .map_err(|err| ShaderCompileError(format!("MSL entry point {entry}: {err}")))?
                    .clone();

                CompiledShaderArtifact::Msl {
                    source,
                    entry_point: resolved_entry,
                }
            }
        };

        Ok(vacant.insert((artifact, Self::reflect_module(&module))))
    }

    /// Parses and validates `wgsl` and counts resource bindings across global variables.
    ///
    /// Sampled textures (`ImageClass::Sampled`, `Depth`, `External`) are counted under
    /// `num_samplers` to match SDL3 GPU shader metadata conventions.
    pub fn reflect_wgsl(wgsl: &str) -> Result<ShaderReflection, ShaderCompileError> {
        let module = parse_wgsl(wgsl)?;
        validate_module(&module)?;
        Ok(Self::reflect_module(&module))
    }

    fn reflect_module(module: &naga::Module) -> ShaderReflection {
        let mut reflection = ShaderReflection::default();

        for (_, var) in module.global_variables.iter() {
            if var.binding.is_none() {
                continue;
            }
            match var.space {
                AddressSpace::Uniform => reflection.num_uniform_buffers += 1,
                AddressSpace::Storage { .. } => reflection.num_storage_buffers += 1,
                AddressSpace::Handle => match &module.types[var.ty].inner {
                    TypeInner::Image { class, .. } => match class {
                        ImageClass::Storage { .. } => reflection.num_storage_textures += 1,
                        ImageClass::Sampled { .. }
                        | ImageClass::Depth { .. }
                        | ImageClass::External => reflection.num_samplers += 1,
                    },
                    TypeInner::BindingArray { base, .. } => match &module.types[*base].inner {
                        TypeInner::Image { class, .. } => match class {
                            ImageClass::Storage { .. } => reflection.num_storage_textures += 1,
                            ImageClass::Sampled { .. }
                            | ImageClass::Depth { .. }
                            | ImageClass::External => reflection.num_samplers += 1,
                        },
                        _ => {}
                    },
                    _ => {}
                },
                _ => {}
            }
        }

        reflection
    }
}

/// SDL binds the Nth sampled texture and its sampler at the same slot.
/// WGSL requires distinct bindings. MSL has independent argument tables
/// while SPIR-V can alias both variables to a combined image sampler.
#[derive(Default)]
struct ShaderBindings {
    msl: naga::back::msl::EntryPointResources,
    spv: naga::back::spv::BindingMap,
}

fn sdl_bindings(
    module: &naga::Module,
    stage: ShaderStage,
) -> Result<ShaderBindings, ShaderCompileError> {
    use naga::back::msl::{BindSamplerTarget, BindTarget};
    use naga::back::spv::BindingInfo;

    let set = match stage {
        ShaderStage::Vertex => 0,
        ShaderStage::Fragment => 2,
    };
    let mut resources = ShaderBindings::default();
    let mut vars: Vec<_> = module
        .global_variables
        .iter()
        .filter_map(|(_, var)| var.binding.map(|binding| (binding, var)))
        .collect();
    // Within each class SDL follows binding order. Storage resources
    // follow sampled textures in SPIR-V and uniform buffers in MSL.
    vars.sort_by_key(|(binding, var)| {
        let order = match (&var.space, &module.types[var.ty].inner) {
            (AddressSpace::Storage { .. }, _) => 2,
            (
                _,
                TypeInner::Image {
                    class: ImageClass::Storage { .. },
                    ..
                },
            ) => 1,
            _ => 0,
        };
        (order, *binding)
    });
    let (mut tex, mut sampler, mut buffer) = (0u8, 0u8, 0u8);
    let mut data_binding = 0;
    for (binding, var) in vars {
        let mut target = BindTarget::default();
        let (slot, descriptor_set, index) = match module.types[var.ty].inner {
            TypeInner::Image { .. } => {
                target.texture = Some(tex);
                let index = u32::from(tex);
                data_binding = index + 1;
                (&mut tex, set, index)
            }
            TypeInner::Sampler { .. } => {
                target.sampler = Some(BindSamplerTarget::Resource(sampler));
                let index = u32::from(sampler);
                (&mut sampler, set, index)
            }
            _ => {
                target.buffer = Some(buffer);
                if var.space == AddressSpace::Uniform {
                    let index = u32::from(buffer);
                    (&mut buffer, set + 1, index)
                } else {
                    data_binding += 1;
                    (&mut buffer, set, data_binding - 1)
                }
            }
        };
        *slot = slot
            .checked_add(1)
            .ok_or_else(|| ShaderCompileError("too many shader resources".into()))?;
        resources.msl.resources.insert(binding, target);
        resources.spv.insert(
            binding,
            BindingInfo {
                descriptor_set,
                binding: index,
                ..Default::default()
            },
        );
    }
    Ok(resources)
}

fn parse_wgsl(wgsl: &str) -> Result<naga::Module, ShaderCompileError> {
    naga::front::wgsl::parse_str(wgsl)
        .map_err(|err| ShaderCompileError(format!("WGSL parse error: {err}")))
}

fn validate_module(module: &naga::Module) -> Result<naga::valid::ModuleInfo, ShaderCompileError> {
    Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(module)
        .map_err(|err| ShaderCompileError(format!("WGSL validation error: {err}")))
}

fn to_naga_stage(stage: ShaderStage) -> naga::ShaderStage {
    match stage {
        ShaderStage::Vertex => naga::ShaderStage::Vertex,
        ShaderStage::Fragment => naga::ShaderStage::Fragment,
    }
}

/// FNV-1a 64-bit hash used for content-addressed shader artifact caching.
fn fnv1a_64(bytes: &[u8]) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    let mut hash = FNV_OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_WGSL: &str = r#"
struct Globals {
    mvp: mat4x4<f32>,
};

@group(0) @binding(0)
var<uniform> globals: Globals;

@group(0) @binding(1)
var diffuse_tex: texture_2d<f32>;

@group(0) @binding(2)
var diffuse_sampler: sampler;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.clip_position = globals.mvp * vec4<f32>(in.position, 1.0);
    out.uv = in.uv;
    out.color = in.color;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let texel = textureSample(diffuse_tex, diffuse_sampler, in.uv);
    return texel * in.color;
}
"#;

    #[test]
    fn compiles_wgsl_to_both_msl_and_spirv_without_os_cfg() {
        let mut compiler = NagaShaderCompiler::new();
        let msl = compiler
            .compile_wgsl(TEST_WGSL, ShaderStage::Vertex, "vs_main", ShaderFormatCap::Msl)
            .unwrap();
        let spv = compiler
            .compile_wgsl(TEST_WGSL, ShaderStage::Vertex, "vs_main", ShaderFormatCap::SpirV)
            .unwrap();
        assert!(matches!(msl, CompiledShaderArtifact::Msl { source, .. } if source.contains("vertex")));
        assert!(matches!(spv, CompiledShaderArtifact::SpirV(words) if words[0] == 0x0723_0203));
    }

    #[test]
    fn compiles_fragment_stage_and_caches_artifacts() {
        let mut compiler = NagaShaderCompiler::new();
        assert_eq!(compiler.cache_len(), 0);

        let msl_first = compiler
            .compile_wgsl(
                TEST_WGSL,
                ShaderStage::Fragment,
                "fs_main",
                ShaderFormatCap::Msl,
            )
            .unwrap();
        assert_eq!(compiler.cache_len(), 1);

        let (msl_second, reflected) = compiler
            .compile_with_reflection(
                TEST_WGSL,
                ShaderStage::Fragment,
                "fs_main",
                ShaderFormatCap::Msl,
            )
            .unwrap();
        assert_eq!(
            reflected,
            &NagaShaderCompiler::reflect_wgsl(TEST_WGSL).unwrap()
        );
        assert_eq!(&msl_first, msl_second);
        assert_eq!(compiler.cache_len(), 1);
        assert!(matches!(
            msl_first,
            CompiledShaderArtifact::Msl { source, .. } if source.contains("fragment")
        ));

        let spv = compiler
            .compile_wgsl(
                TEST_WGSL,
                ShaderStage::Fragment,
                "fs_main",
                ShaderFormatCap::SpirV,
            )
            .unwrap();
        assert_eq!(compiler.cache_len(), 2);
        assert!(matches!(spv, CompiledShaderArtifact::SpirV(words) if words[0] == 0x0723_0203));
    }

    #[test]
    fn pairs_color_and_cube_samplers_in_both_shader_formats() {
        // Deliberately declare the second pair before the first.
        let wgsl = r#"
@group(2) @binding(2) var env: texture_cube<f32>;
@group(2) @binding(3) var env_sampler: sampler;
@group(3) @binding(0) var<uniform> weight: vec4<f32>;
@group(2) @binding(0) var paint: texture_2d<f32>;
@group(2) @binding(1) var paint_sampler: sampler;

@fragment fn fs_main(@location(0) normal: vec3<f32>) -> @location(0) vec4<f32> {
    return mix(textureSample(paint, paint_sampler, normal.xy),
               textureSample(env, env_sampler, normal), weight);
}
"#;
        let mut compiler = NagaShaderCompiler::new();
        let reflection = NagaShaderCompiler::reflect_wgsl(wgsl).unwrap();
        assert_eq!(reflection.num_samplers, 2);
        assert_eq!(reflection.num_uniform_buffers, 1);
        let CompiledShaderArtifact::Msl { source, .. } = compiler
            .compile_wgsl(wgsl, ShaderStage::Fragment, "fs_main", ShaderFormatCap::Msl)
            .unwrap()
        else {
            panic!("expected MSL");
        };
        for declaration in [
            "paint [[texture(0)]]",
            "env [[texture(1)]]",
            "paint_sampler [[sampler(0)]]",
            "env_sampler [[sampler(1)]]",
            "weight [[buffer(0)]]",
        ] {
            assert!(
                source.contains(declaration),
                "missing {declaration} in {source}"
            );
        }
        let CompiledShaderArtifact::SpirV(words) = compiler
            .compile_wgsl(
                wgsl,
                ShaderStage::Fragment,
                "fs_main",
                ShaderFormatCap::SpirV,
            )
            .unwrap()
        else {
            panic!("expected SPIR-V");
        };
        // Read OpDecorate Binding (33) and DescriptorSet (34) on each variable.
        let mut descriptors = HashMap::<u32, [u32; 2]>::new();
        let mut pos = 5;
        while pos < words.len() {
            let size = (words[pos] >> 16) as usize;
            assert!(size > 0);
            if words[pos] & 0xffff == 71 && matches!(words[pos + 2], 33 | 34) {
                let pair = descriptors.entry(words[pos + 1]).or_insert([u32::MAX; 2]);
                pair[(34 - words[pos + 2]) as usize] = words[pos + 3];
            }
            pos += size;
        }
        let mut slots = descriptors.into_values().collect::<Vec<_>>();
        slots.sort_unstable();
        assert_eq!(slots, [[2, 0], [2, 0], [2, 1], [2, 1], [3, 0]]);
        let vs = sdl_bindings(&parse_wgsl(TEST_WGSL).unwrap(), ShaderStage::Vertex).unwrap();
        assert_eq!(
            vs.spv[&naga::ResourceBinding {
                group: 0,
                binding: 0
            }]
                .descriptor_set,
            1
        );
    }

    #[test]
    fn reflects_wgsl_resource_binding_counts() {
        let reflection = NagaShaderCompiler::reflect_wgsl(TEST_WGSL).unwrap();
        assert_eq!(
            reflection,
            ShaderReflection {
                num_samplers: 1,
                num_uniform_buffers: 1,
                num_storage_buffers: 0,
                num_storage_textures: 0,
            }
        );
    }
}
