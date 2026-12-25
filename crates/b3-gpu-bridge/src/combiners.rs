//! Xbox NV097 / NV2A register combiner → WGSL fragment shader translator.

use std::fmt::Write;

/// A single NV097 general register combiner stage's input and output control words.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CombinerStage {
    pub rgb_icw: u32,
    pub alpha_icw: u32,
    pub rgb_ocw: u32,
    pub alpha_ocw: u32,
}

/// Complete NV097 register combiner pipeline state used as a shader cache key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CombinerState {
    pub num_stages: u8,
    pub stages: [CombinerStage; 8],
    pub final_cw0: u32,
    pub final_cw1: u32,
    pub alpha_test_enabled: bool,
    pub alpha_func: u8,
    pub alpha_ref: u8,
    pub fog_enabled: bool,
    pub bound_textures: u8,
}

/// Decoded 8-bit NV097 combiner operand byte.
#[derive(Clone, Copy, Debug)]
struct CombinerInput {
    reg: u8,
    alpha_rep: bool,
    mapping: u8,
}

impl CombinerInput {
    const fn decode(byte: u8) -> Self {
        Self {
            reg: byte & 0x0F,
            alpha_rep: (byte & 0x10) != 0,
            mapping: (byte >> 5) & 0x07,
        }
    }
}

fn format_rgb_source(inp: CombinerInput, stage_idx: usize, retail: bool) -> String {
    let base = match inp.reg {
        0x0 => "vec3<f32>(0.0)".to_string(),
        0x1 => format!("uniforms.constants[{}u].rgb", stage_idx * 2),
        0x2 => format!("uniforms.constants[{}u].rgb", stage_idx * 2 + 1),
        0x3 => "uniforms.fog_color.rgb".to_string(),
        0x4 => "v0.rgb".to_string(),
        0x5 => "v1.rgb".to_string(),
        0x8 => "t0.rgb".to_string(),
        0x9 => "t1.rgb".to_string(),
        0xA => "t2.rgb".to_string(),
        0xB => "t3.rgb".to_string(),
        0xC => "r0.rgb".to_string(),
        0xD => "r1.rgb".to_string(),
        0xE => "(v1.rgb + r0.rgb)".to_string(),
        0xF => "ef_prod".to_string(),
        _ => "vec3<f32>(0.0)".to_string(),
    };

    let swizzled = if inp.alpha_rep {
        match inp.reg {
            0x0 => "vec3<f32>(0.0)".to_string(),
            0x1 => format!("vec3<f32>(uniforms.constants[{}u].a)", stage_idx * 2),
            0x2 => format!("vec3<f32>(uniforms.constants[{}u].a)", stage_idx * 2 + 1),
            0x3 if retail => "vec3<f32>(fog_alpha)".to_string(),
            0x3 => "vec3<f32>(uniforms.fog_color.a)".to_string(),
            0x4 => "vec3<f32>(v0.a)".to_string(),
            0x5 => "vec3<f32>(v1.a)".to_string(),
            0x8 => "vec3<f32>(t0.a)".to_string(),
            0x9 => "vec3<f32>(t1.a)".to_string(),
            0xA => "vec3<f32>(t2.a)".to_string(),
            0xB => "vec3<f32>(t3.a)".to_string(),
            0xC => "vec3<f32>(r0.a)".to_string(),
            0xD => "vec3<f32>(r1.a)".to_string(),
            0xE => "vec3<f32>(v1.a + r0.a)".to_string(),
            0xF => "ef_prod".to_string(),
            _ => "vec3<f32>(0.0)".to_string(),
        }
    } else {
        base
    };

    match inp.mapping {
        0 => format!("max({swizzled}, vec3<f32>(0.0))"),
        1 => format!("(vec3<f32>(1.0) - clamp({swizzled}, vec3<f32>(0.0), vec3<f32>(1.0)))"),
        2 => format!("(2.0 * max({swizzled}, vec3<f32>(0.0)) - vec3<f32>(1.0))"),
        3 => format!("(-2.0 * max({swizzled}, vec3<f32>(0.0)) + vec3<f32>(1.0))"),
        4 => format!("(max({swizzled}, vec3<f32>(0.0)) - vec3<f32>(0.5))"),
        5 => format!("(vec3<f32>(0.5) - max({swizzled}, vec3<f32>(0.0)))"),
        6 => swizzled,
        7 => format!("(-({swizzled}))"),
        _ => swizzled,
    }
}

fn format_alpha_source(inp: CombinerInput, stage_idx: usize, retail: bool) -> String {
    // The alpha portion of an NV2A combiner selects blue or alpha.
    let component = if retail && !inp.alpha_rep { "b" } else { "a" };
    let base = match inp.reg {
        0x0 => "0.0".to_string(),
        0x1 => format!("uniforms.constants[{}u].{component}", stage_idx * 2),
        0x2 => format!("uniforms.constants[{}u].{component}", stage_idx * 2 + 1),
        0x3 if retail && inp.alpha_rep => "fog_alpha".into(),
        0x3 => format!("uniforms.fog_color.{component}"),
        0x4 => format!("v0.{component}"),
        0x5 => format!("v1.{component}"),
        0x8 => format!("t0.{component}"),
        0x9 => format!("t1.{component}"),
        0xA => format!("t2.{component}"),
        0xB => format!("t3.{component}"),
        0xC => format!("r0.{component}"),
        0xD => format!("r1.{component}"),
        0xE => "(v1.a + r0.a)".to_string(),
        0xF => "ef_prod.x".to_string(),
        _ => "0.0".to_string(),
    };

    match inp.mapping {
        0 => format!("max({base}, 0.0)"),
        1 => format!("(1.0 - clamp({base}, 0.0, 1.0))"),
        2 => format!("(2.0 * max({base}, 0.0) - 1.0)"),
        3 => format!("(-2.0 * max({base}, 0.0) + 1.0)"),
        4 => format!("(max({base}, 0.0) - 0.5)"),
        5 => format!("(0.5 - max({base}, 0.0))"),
        6 => base,
        7 => format!("(-({base}))"),
        _ => base,
    }
}

fn apply_bias_scale_rgb(expr: &str, op: u32) -> String {
    match op & 0x7 {
        1 => format!("({expr} - vec3<f32>(0.5))"),
        2 => format!("({expr} * 2.0)"),
        3 => format!("(({expr} - vec3<f32>(0.5)) * 2.0)"),
        4 => format!("({expr} * 4.0)"),
        6 => format!("({expr} * 0.5)"),
        _ => expr.to_string(),
    }
}

fn apply_bias_scale_alpha(expr: &str, op: u32) -> String {
    match op & 0x7 {
        1 => format!("({expr} - 0.5)"),
        2 => format!("({expr} * 2.0)"),
        3 => format!("(({expr} - 0.5) * 2.0)"),
        4 => format!("({expr} * 4.0)"),
        6 => format!("({expr} * 0.5)"),
        _ => expr.to_string(),
    }
}

fn reg_name_for_dst(dst: u32) -> Option<&'static str> {
    match dst & 0x0F {
        0x4 => Some("v0"),
        0x5 => Some("v1"),
        0x8 => Some("t0"),
        0x9 => Some("t1"),
        0xA => Some("t2"),
        0xB => Some("t3"),
        0xC => Some("r0"),
        0xD => Some("r1"),
        _ => None,
    }
}

/// Build a valid WGSL fragment shader implementing the given NV097 register combiner state.
pub fn build_fragment_wgsl(state: &CombinerState) -> String {
    build_combiner_wgsl(state, None)
}

/// Supported NV097 texture shader operations for the first two stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureProgram {
    Projective,
    Cube,
    BumpEnv,
    PassThrough,
}

/// The Xbox program and its register combiners share one per-draw upload.
/// The final combiner has a distinct pair of constant registers.
pub fn build_programmable_fragment_wgsl(state: &CombinerState, modes: TextureProgram) -> String {
    build_combiner_wgsl(state, Some(modes))
}

fn build_combiner_wgsl(state: &CombinerState, modes: Option<TextureProgram>) -> String {
    let retail = modes.is_some();
    let mut out = String::with_capacity(4096);

    let _ = writeln!(
        out,
        "// Generated by b3-gpu-bridge::combiners (stages={}, bound_textures=0x{:02x})",
        state.num_stages.min(8),
        state.bound_textures
    );

    let vertex_bank = if retail {
        "    vertex: array<vec4<f32>, 192>,"
    } else {
        ""
    };
    let constants = if retail { 18 } else { 16 };
    let final_index = if retail { 8 } else { 0 };
    let uv_type = if retail { "vec4<f32>" } else { "vec2<f32>" };
    let bump_matrix = if retail {
        "    bump_matrix: vec4<f32>,"
    } else {
        ""
    };
    let _ = write!(
        out,
        r#"
struct CombinerUniforms {{
{vertex_bank}
    constants: array<vec4<f32>, {constants}>,
    fog_color: vec4<f32>,
    fog_params: vec4<f32>,
    alpha_ref: vec4<f32>,
{bump_matrix}
}};

@group(3) @binding(0) var<uniform> uniforms: CombinerUniforms;
"#
    );
    let mut binding = 0;
    for i in 0..4 {
        if state.bound_textures & (1 << i) == 0 {
            continue;
        }
        let ty = if i == 1 && modes == Some(TextureProgram::Cube) {
            "texture_cube"
        } else {
            "texture_2d"
        };
        let _ = writeln!(out, "@group(2) @binding({binding}) var tex{i}: {ty}<f32>;");
        let _ = writeln!(
            out,
            "@group(2) @binding({}) var samp{i}: sampler;",
            binding + 1
        );
        binding += 2;
    }
    let _ = write!(
        out,
        r#"
struct FragmentInput {{
    @builtin(position) position: vec4<f32>,
    @location(0) color0: vec4<f32>,
    @location(1) color1: vec4<f32>,
    @location(2) uv0: {uv_type},
    @location(3) uv1: {uv_type},
    @location(4) uv2: vec2<f32>,
    @location(5) uv3: vec2<f32>,
    @location(6) fog_factor: f32,
}};

@fragment
fn fs_main(in: FragmentInput) -> @location(0) vec4<f32> {{
    var v0: vec4<f32> = in.color0;
    var v1: vec4<f32> = in.color1;
    var r0: vec4<f32> = vec4<f32>(0.0);
    var r1: vec4<f32> = vec4<f32>(0.0);
    var ef_prod: vec3<f32> = vec3<f32>(0.0);
"#
    );

    if retail {
        let _ = writeln!(
            out,
            "    let fog_alpha = clamp(uniforms.fog_params.x + uniforms.fog_params.y * in.fog_factor, 0.0, 1.0);"
        );
    }
    for i in 0..4u8 {
        let value = if i == 0 && modes == Some(TextureProgram::PassThrough) {
            "in.uv0".to_owned()
        } else if (state.bound_textures & (1 << i)) != 0 {
            let coord = match (i, modes) {
                (0, Some(_)) => "in.uv0.xy / in.uv0.w".to_owned(),
                (1, Some(TextureProgram::Cube)) => "in.uv1.xyz".to_owned(),
                (1, Some(TextureProgram::BumpEnv)) => {
                    let _ = writeln!(
                        out,
                        "    let bump = max((t0.rg * 255.0 - vec2<f32>(128.0)) / 127.0, vec2<f32>(-1.0));"
                    );
                    "in.uv1.xy + vec2<f32>(dot(uniforms.bump_matrix.xy, bump), dot(uniforms.bump_matrix.zw, bump))".to_owned()
                }
                (1, Some(_)) => "in.uv1.xy / in.uv1.w".to_owned(),
                _ => format!("in.uv{i}"),
            };
            format!("textureSample(tex{i}, samp{i}, {coord})")
        } else {
            "vec4<f32>(1.0)".to_owned()
        };
        let _ = writeln!(out, "    var t{i}: vec4<f32> = {value};");
    }
    let _ = writeln!(out);

    let stage_count = (state.num_stages as usize).min(8);
    for (idx, stage) in state.stages.iter().take(stage_count).enumerate() {
        let _ = writeln!(out, "    // Stage {idx}");
        let _ = writeln!(out, "    {{");

        // RGB ICW
        let a_rgb = format_rgb_source(
            CombinerInput::decode((stage.rgb_icw >> 24) as u8),
            idx,
            retail,
        );
        let b_rgb = format_rgb_source(
            CombinerInput::decode((stage.rgb_icw >> 16) as u8),
            idx,
            retail,
        );
        let c_rgb = format_rgb_source(
            CombinerInput::decode((stage.rgb_icw >> 8) as u8),
            idx,
            retail,
        );
        let d_rgb = format_rgb_source(CombinerInput::decode(stage.rgb_icw as u8), idx, retail);

        let rgb_cd_dst = stage.rgb_ocw & 0xF;
        let rgb_ab_dst = (stage.rgb_ocw >> 4) & 0xF;
        let rgb_sum_dst = (stage.rgb_ocw >> 8) & 0xF;
        let ab_dot = (stage.rgb_ocw & (1 << 13)) != 0;
        let cd_dot = (stage.rgb_ocw & (1 << 12)) != 0;
        let rgb_mux = (stage.rgb_ocw & (1 << 14)) != 0;
        let rgb_op = (stage.rgb_ocw >> 15) & 0x7;

        let ab_expr = if ab_dot {
            format!("vec3<f32>(dot({a_rgb}, {b_rgb}))")
        } else {
            format!("({a_rgb} * {b_rgb})")
        };
        let cd_expr = if cd_dot {
            format!("vec3<f32>(dot({c_rgb}, {d_rgb}))")
        } else {
            format!("({c_rgb} * {d_rgb})")
        };

        let _ = writeln!(out, "        let s_rgb_ab: vec3<f32> = {ab_expr};");
        let _ = writeln!(out, "        let s_rgb_cd: vec3<f32> = {cd_expr};");
        if rgb_mux {
            let _ = writeln!(
                out,
                "        let s_rgb_sum: vec3<f32> = select(s_rgb_ab, s_rgb_cd, r0.a >= 0.5);"
            );
        } else {
            let _ = writeln!(
                out,
                "        let s_rgb_sum: vec3<f32> = s_rgb_ab + s_rgb_cd;"
            );
        }

        // Alpha ICW
        let a_a = format_alpha_source(
            CombinerInput::decode((stage.alpha_icw >> 24) as u8),
            idx,
            retail,
        );
        let b_a = format_alpha_source(
            CombinerInput::decode((stage.alpha_icw >> 16) as u8),
            idx,
            retail,
        );
        let c_a = format_alpha_source(
            CombinerInput::decode((stage.alpha_icw >> 8) as u8),
            idx,
            retail,
        );
        let d_a = format_alpha_source(CombinerInput::decode(stage.alpha_icw as u8), idx, retail);

        let a_cd_dst = stage.alpha_ocw & 0xF;
        let a_ab_dst = (stage.alpha_ocw >> 4) & 0xF;
        let a_sum_dst = (stage.alpha_ocw >> 8) & 0xF;
        let a_mux = (stage.alpha_ocw & (1 << 14)) != 0;
        let a_op = (stage.alpha_ocw >> 15) & 0x7;

        let _ = writeln!(out, "        let s_a_ab: f32 = ({a_a} * {b_a});");
        let _ = writeln!(out, "        let s_a_cd: f32 = ({c_a} * {d_a});");
        if a_mux {
            let _ = writeln!(
                out,
                "        let s_a_sum: f32 = select(s_a_ab, s_a_cd, r0.a >= 0.5);"
            );
        } else {
            let _ = writeln!(out, "        let s_a_sum: f32 = s_a_ab + s_a_cd;");
        }

        // Commit RGB outputs (after evaluating both RGB and Alpha sources).
        if let Some(dst) = reg_name_for_dst(rgb_ab_dst) {
            let scaled = apply_bias_scale_rgb("s_rgb_ab", rgb_op);
            let _ = writeln!(
                out,
                "        {dst} = vec4<f32>(clamp({scaled}, vec3<f32>(-1.0), vec3<f32>(1.0)), {dst}.a);"
            );
        }
        if let Some(dst) = reg_name_for_dst(rgb_cd_dst) {
            let scaled = apply_bias_scale_rgb("s_rgb_cd", rgb_op);
            let _ = writeln!(
                out,
                "        {dst} = vec4<f32>(clamp({scaled}, vec3<f32>(-1.0), vec3<f32>(1.0)), {dst}.a);"
            );
        }
        if let Some(dst) = reg_name_for_dst(rgb_sum_dst) {
            let scaled = apply_bias_scale_rgb("s_rgb_sum", rgb_op);
            let _ = writeln!(
                out,
                "        {dst} = vec4<f32>(clamp({scaled}, vec3<f32>(-1.0), vec3<f32>(1.0)), {dst}.a);"
            );
        }

        // Commit Alpha outputs.
        if let Some(dst) = reg_name_for_dst(a_ab_dst) {
            let scaled = apply_bias_scale_alpha("s_a_ab", a_op);
            let _ = writeln!(
                out,
                "        {dst}.a = clamp({scaled}, -1.0, 1.0);"
            );
        }
        if let Some(dst) = reg_name_for_dst(a_cd_dst) {
            let scaled = apply_bias_scale_alpha("s_a_cd", a_op);
            let _ = writeln!(
                out,
                "        {dst}.a = clamp({scaled}, -1.0, 1.0);"
            );
        }
        if let Some(dst) = reg_name_for_dst(a_sum_dst) {
            let scaled = apply_bias_scale_alpha("s_a_sum", a_op);
            let _ = writeln!(
                out,
                "        {dst}.a = clamp({scaled}, -1.0, 1.0);"
            );
        }

        let _ = writeln!(out, "    }}");
    }

    // Final combiner: A*B + (1-A)*C + D, alpha = G.
    let _ = writeln!(out, "\n    // Final combiner");
    let e_in = format_rgb_source(
        CombinerInput::decode((state.final_cw1 >> 24) as u8),
        final_index,
        retail,
    );
    let f_in = format_rgb_source(
        CombinerInput::decode((state.final_cw1 >> 16) as u8),
        final_index,
        retail,
    );
    let _ = writeln!(out, "    ef_prod = ({e_in}) * ({f_in});");

    let fa = format_rgb_source(
        CombinerInput::decode((state.final_cw0 >> 24) as u8),
        final_index,
        retail,
    );
    let fb = format_rgb_source(
        CombinerInput::decode((state.final_cw0 >> 16) as u8),
        final_index,
        retail,
    );
    let fc = format_rgb_source(
        CombinerInput::decode((state.final_cw0 >> 8) as u8),
        final_index,
        retail,
    );
    let fd = format_rgb_source(
        CombinerInput::decode(state.final_cw0 as u8),
        final_index,
        retail,
    );

    let g_byte = (state.final_cw1 >> 8) as u8;
    let fg = if g_byte == 0 && !retail {
        if stage_count > 0 {
            "r0.a".to_string()
        } else {
            "v0.a".to_string()
        }
    } else {
        format_alpha_source(CombinerInput::decode(g_byte), final_index, retail)
    };

    let _ = writeln!(out, "    let final_a: vec3<f32> = {fa};");
    let _ = writeln!(out, "    let final_b: vec3<f32> = {fb};");
    let _ = writeln!(out, "    let final_c: vec3<f32> = {fc};");
    let _ = writeln!(out, "    let final_d: vec3<f32> = {fd};");
    let _ = writeln!(
        out,
        "    var out_rgb: vec3<f32> = clamp(final_a * final_b + (vec3<f32>(1.0) - final_a) * final_c + final_d, vec3<f32>(0.0), vec3<f32>(1.0));"
    );
    let _ = writeln!(out, "    let out_alpha: f32 = clamp({fg}, 0.0, 1.0);");

    if state.alpha_test_enabled {
        let _ = writeln!(out, "\n    // Alpha test (func={})", state.alpha_func);
        let _ = writeln!(out, "    let alpha_thresh: f32 = uniforms.alpha_ref.x;");
        match state.alpha_func {
            0 => {
                let _ = writeln!(out, "    discard;");
            }
            1 => {
                let _ = writeln!(out, "    if !(out_alpha < alpha_thresh) {{ discard; }}");
            }
            2 => {
                let _ = writeln!(
                    out,
                    "    if !(abs(out_alpha - alpha_thresh) < 0.002) {{ discard; }}"
                );
            }
            3 => {
                let _ = writeln!(out, "    if !(out_alpha <= alpha_thresh) {{ discard; }}");
            }
            4 => {
                let _ = writeln!(out, "    if !(out_alpha > alpha_thresh) {{ discard; }}");
            }
            5 => {
                let _ = writeln!(
                    out,
                    "    if !(abs(out_alpha - alpha_thresh) >= 0.002) {{ discard; }}"
                );
            }
            6 => {
                let _ = writeln!(out, "    if !(out_alpha >= alpha_thresh) {{ discard; }}");
            }
            _ => {}
        }
    }

    if state.fog_enabled {
        let _ = writeln!(out, "\n    // Fog blend");
        let _ = writeln!(out, "    let fog_f: f32 = clamp(in.fog_factor, 0.0, 1.0);");
        let _ = writeln!(
            out,
            "    out_rgb = mix(uniforms.fog_color.rgb, out_rgb, fog_f);"
        );
    }

    let _ = writeln!(out, "\n    return vec4<f32>(out_rgb, out_alpha);");
    let _ = writeln!(out, "}}");

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate_wgsl(src: &str) {
        let module = naga::front::wgsl::parse_str(src)
            .unwrap_or_else(|e| panic!("WGSL parse failed:\n{e}\n--- source ---\n{src}"));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("WGSL validation failed:\n{e}\n--- source ---\n{src}"));
    }

    const fn pack_icw(a: u8, b: u8, c: u8, d: u8) -> u32 {
        ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | (d as u32)
    }

    const fn pack_ocw(cd_dst: u32, ab_dst: u32, sum_dst: u32, flags: u32, op: u32) -> u32 {
        (cd_dst & 0xF) | ((ab_dst & 0xF) << 4) | ((sum_dst & 0xF) << 8) | flags | ((op & 0x7) << 15)
    }

    #[test]
    fn builds_valid_two_stage_combiner_with_alpha_test_and_fog() {
        let mut stages: [CombinerStage; 8] = std::array::from_fn(|_| CombinerStage::default());
        // Stage 0: r0 = t0 * v0
        stages[0] = CombinerStage {
            rgb_icw: pack_icw(0x08, 0x04, 0x00, 0x00),
            alpha_icw: pack_icw(0x08, 0x04, 0x00, 0x00),
            rgb_ocw: pack_ocw(0x0, 0xC, 0x0, 0, 0),
            alpha_ocw: pack_ocw(0x0, 0xC, 0x0, 0, 0),
        };
        // Stage 1: r0 = r0 * t1 + c0
        stages[1] = CombinerStage {
            rgb_icw: pack_icw(0x0C, 0x09, 0x01, 0x20), // c0 * expand(0)
            alpha_icw: pack_icw(0x0C, 0x09, 0x00, 0x00),
            rgb_ocw: pack_ocw(0x0, 0x0, 0xC, 0, 2), // scale by 2
            alpha_ocw: pack_ocw(0x0, 0xC, 0x0, 0, 0),
        };

        let state = CombinerState {
            num_stages: 2,
            stages,
            // Final: A=v1.a (0x15), B=r0 (0x0C), C=t0 (0x08), D=v1 (0x05)
            final_cw0: pack_icw(0x15, 0x0C, 0x08, 0x05),
            // E=0, F=0, G=r0.a (0x0C)
            final_cw1: pack_icw(0x00, 0x00, 0x0C, 0x00),
            alpha_test_enabled: true,
            alpha_func: 6, // GREATEREQUAL
            alpha_ref: 128,
            fog_enabled: true,
            bound_textures: 0b0011,
        };

        let wgsl = build_fragment_wgsl(&state);
        assert!(wgsl.contains("textureSample(tex0, samp0, in.uv0)"));
        assert!(wgsl.contains("textureSample(tex1, samp1, in.uv1)"));
        assert!(wgsl.contains("discard;"));
        assert!(wgsl.contains("mix(uniforms.fog_color.rgb"));
        validate_wgsl(&wgsl);
    }

    #[test]
    fn programmable_combiners_sample_a_cube_and_select_blue_for_alpha() {
        let mut state = CombinerState {
            num_stages: 8,
            bound_textures: 3,
            final_cw0: pack_icw(1, 0x1d, 0, 0x0c),
            final_cw1: pack_icw(0, 0, 0x20, 0x80),
            ..Default::default()
        };
        state.stages[3].rgb_icw = pack_icw(0x1c, 0xc9, 0xcc, 0x3c);
        state.stages[3].rgb_ocw = pack_ocw(0, 0, 0xc, 0, 0);
        state.stages[6].alpha_icw = pack_icw(0xdd, 0x30, 0xc1, 0x50);
        state.stages[6].alpha_ocw = pack_ocw(0, 0, 0xd, 0, 0);
        let src = build_programmable_fragment_wgsl(&state, TextureProgram::Cube);
        for expected in [
            "texture_cube<f32>",
            "uv1: vec4<f32>",
            "textureSample(tex1, samp1, in.uv1.xyz)",
            "uniforms.constants[12u].b",
            "uniforms.constants[16u].rgb",
            "array<vec4<f32>, 192>",
            "array<vec4<f32>, 18>",
        ] {
            assert!(src.contains(expected), "missing {expected}");
        }
        validate_wgsl(&src);
    }

    #[test]
    fn projected_bump_and_passthrough_coordinates_feed_fog_and_alpha_test() {
        let mut state = CombinerState {
            num_stages: 1,
            bound_textures: 3,
            final_cw0: pack_icw(0x13, 0xc, 3, 0),
            final_cw1: pack_icw(0, 0, 0x1c, 0x80),
            alpha_test_enabled: true,
            alpha_func: 4,
            ..Default::default()
        };
        let bump = build_programmable_fragment_wgsl(&state, TextureProgram::BumpEnv);
        for expected in [
            "in.uv0.xy / in.uv0.w",
            "dot(uniforms.bump_matrix.xy, bump)",
            "vec3<f32>(fog_alpha)",
            "out_alpha > alpha_thresh",
        ] {
            assert!(bump.contains(expected), "missing {expected}");
        }
        validate_wgsl(&bump);
        state.bound_textures = 0;
        let pass = build_programmable_fragment_wgsl(&state, TextureProgram::PassThrough);
        assert!(pass.contains("var t0: vec4<f32> = in.uv0;"));
        assert!(!pass.contains("textureSample("));
        validate_wgsl(&pass);
    }

    #[test]
    fn builds_valid_default_combiner() {
        let wgsl = build_fragment_wgsl(&CombinerState::default());
        validate_wgsl(&wgsl);
    }
}
