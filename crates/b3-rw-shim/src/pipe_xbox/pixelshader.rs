//! RenderWare 3.6 Xbox atomic material shader and combiner generation.

use b3_gpu_bridge::combiners::{CombinerStage, CombinerState, build_fragment_wgsl};

/// Material properties extracted from a RenderWare `RpMaterial` for Xbox atomic rendering.
#[derive(Clone, Debug, PartialEq)]
pub struct MaterialProps {
    /// Base RGBA surface color (`[r, g, b, a]`).
    pub base_color: [u8; 4],
    /// Guest virtual address of the diffuse texture (0 when untextured).
    pub texture_va: u32,
    /// Material ambient reflectance coefficient.
    pub ambient: f32,
    /// Material diffuse reflectance coefficient.
    pub diffuse: f32,
    /// Material specular reflectance coefficient.
    pub specular: f32,
    /// Enables environment-map reflection stage (used for vehicle chassis reflections).
    pub envmap_enabled: bool,
}

impl Default for MaterialProps {
    fn default() -> Self {
        Self {
            base_color: [255, 255, 255, 255],
            texture_va: 0,
            ambient: 1.0,
            diffuse: 1.0,
            specular: 0.0,
            envmap_enabled: false,
        }
    }
}

/// WGSL vertex shader matching the unpacked atomic vertex layout (36-byte stride) and
/// the fragment input interface produced by `b3_gpu_bridge::combiners::build_fragment_wgsl`.
pub const ATOMIC_VERTEX_WGSL: &str = r#"
struct AtomicUniforms {
    world_view_proj: mat4x4<f32>,
    world: mat4x4<f32>,
    ambient_color: vec4<f32>,
    dir_light_dir: vec4<f32>,
    dir_light_color: vec4<f32>,
    material_color: vec4<f32>,
    material_props: vec4<f32>,
};

@group(0) @binding(0) var<uniform> uniforms: AtomicUniforms;

struct AtomicVertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) uv0: vec2<f32>,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) color0: vec4<f32>,
    @location(1) color1: vec4<f32>,
    @location(2) uv0: vec2<f32>,
    @location(3) uv1: vec2<f32>,
    @location(4) uv2: vec2<f32>,
    @location(5) uv3: vec2<f32>,
    @location(6) fog_factor: f32,
};

@vertex
fn vs_main(in: AtomicVertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.position = uniforms.world_view_proj * vec4<f32>(in.position, 1.0);

    let n_ws = normalize((uniforms.world * vec4<f32>(in.normal, 0.0)).xyz);
    let light_dir = normalize(-uniforms.dir_light_dir.xyz);
    let n_dot_l = max(dot(n_ws, light_dir), 0.0);

    let lit_rgb = uniforms.ambient_color.rgb * uniforms.material_props.x
        + uniforms.dir_light_color.rgb * (n_dot_l * uniforms.material_props.y);
    let base_col = in.color * uniforms.material_color;

    out.color0 = vec4<f32>(clamp(base_col.rgb * lit_rgb, vec3<f32>(0.0), vec3<f32>(1.0)), base_col.a);
    out.color1 = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    out.uv0 = in.uv0;
    // Spherical reflection coordinates for optional car envmap stage (texture slot 1).
    out.uv1 = n_ws.xy * 0.5 + vec2<f32>(0.5, 0.5);
    out.uv2 = vec2<f32>(0.0, 0.0);
    out.uv3 = vec2<f32>(0.0, 0.0);
    out.fog_factor = 1.0;
    return out;
}
"#;

/// Builds a WGSL fragment shader for a RenderWare atomic material using NV097 register combiners.
///
/// - When `props.texture_va != 0`, texture slot 0 (`t0`) is modulated with lit vertex color (`v0`).
/// - When `props.envmap_enabled` is true, texture slot 1 (`t1`) is added as a reflection pass.
pub fn build_atomic_combiner_wgsl(props: &MaterialProps) -> String {
    let has_tex0 = props.texture_va != 0;
    let has_envmap = props.envmap_enabled;

    let mut bound_textures = 0u8;
    if has_tex0 {
        bound_textures |= 1 << 0;
    }
    if has_envmap {
        bound_textures |= 1 << 1;
    }

    let mut stages: [CombinerStage; 8] = std::array::from_fn(|_| CombinerStage::default());
    let mut num_stages: u8 = 1;

    // Stage 0: r0 = t0 * v0 (textured) or r0 = v0 * 1.0 (untextured).
    if has_tex0 {
        stages[0] = CombinerStage {
            rgb_icw: (0x08 << 24) | (0x04 << 16),
            alpha_icw: (0x18 << 24) | (0x14 << 16),
            rgb_ocw: 0x0C << 4,
            alpha_ocw: 0x0C << 4,
        };
    } else {
        stages[0] = CombinerStage {
            rgb_icw: (0x04 << 24) | (0x20 << 16),
            alpha_icw: (0x14 << 24) | (0x20 << 16),
            rgb_ocw: 0x0C << 4,
            alpha_ocw: 0x0C << 4,
        };
    }

    // Stage 1: r0 = r0 + t1 (car reflection environment map pass).
    if has_envmap {
        stages[1] = CombinerStage {
            rgb_icw: (0x0C << 24) | (0x20 << 16) | (0x09 << 8) | 0x20,
            alpha_icw: (0x0C << 24) | (0x20 << 16),
            rgb_ocw: 0x0C << 8,
            alpha_ocw: 0x0C << 4,
        };
        num_stages = 2;
    }

    // Final combiner outputs D = r0.rgb and G = r0.a.
    let state = CombinerState {
        num_stages,
        stages,
        final_cw0: 0x0000_000C,
        final_cw1: 0x0000_0C00,
        alpha_test_enabled: false,
        alpha_func: 0,
        alpha_ref: 0,
        fog_enabled: false,
        bound_textures,
    };

    build_fragment_wgsl(&state)
}
