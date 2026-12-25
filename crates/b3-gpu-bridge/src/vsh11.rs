//! Xbox NV2A `vsh 1.1` vertex shader microcode → WGSL translator.
//!
//! Each instruction slot is a 128-bit `[u32; 4]` tuple `[w0, w1, w2, w3]`:
//! - `w1[27:25]`: `ilu` opcode (0..=7)
//! - `w1[24:21]`: `mac` opcode (0..=15)
//! - `w1[20:13]`: `const_idx` (0..=255, masked to `c[0..191]`)
//! - `w1[12:9]`:  `v_reg` input vertex attribute index (0..=15)
//! - `w1[8]`:     `a_neg`
//! - `w1[7:0]`:   `a_swz` (4 x 2-bit component selectors: x=[7:6], y=[5:4], z=[3:2], w=[1:0])
//! - `w2[31:28]`: `a_r` temp register index
//! - `w2[27:26]`: `a_mux` (1=r, 2=v, 3=c)
//! - `w2[25]`:    `b_neg`
//! - `w2[24:17]`: `b_swz`
//! - `w2[16:13]`: `b_r`
//! - `w2[12:11]`: `b_mux`
//! - `w2[10]`:    `c_neg`
//! - `w2[9:2]`:   `c_swz`
//! - `w2[1:0]`:   `c_r` high bits (combined with `w3[31:30]`)
//! - `w3[29:28]`: `c_mux`
//! - `w3[27:24]`: `mac_mask` (x=8, y=4, z=2, w=1)
//! - `w3[23:20]`: destination temporary register
//! - `w3[19:16]`: ILU temporary write mask
//! - `w3[15:12]`: independent output write mask
//! - `w3[11]`: destination bank (1 = output, 0 = constant)
//! - `w3[10:3]`: destination index
//! - `w3[2]`: ILU result feeds the output (otherwise MAC)
//! - `w3[1]`: relative constant addressing
//! - `w3[0]`:     `end` (final instruction in program)

use std::fmt::{self, Write};

use b3_platform::gpu::{VertexFormat, VertexLayout};

/// Maximum instruction count supported by Xbox NV2A vertex shader memory.
pub const MAX_VSH11_INSTRUCTIONS: usize = 136;

/// Errors returned by [`translate_xbox_vsh11_to_wgsl`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VshTranslateError {
    EmptyProgram,
    TooManyInstructions(usize),
    UnsupportedInput(u8),
    UnsupportedInstruction(usize),
}

impl fmt::Display for VshTranslateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedInput(slot) => write!(f, "missing vertex input v{slot}"),
            Self::UnsupportedInstruction(index) => {
                write!(f, "unsupported vertex instruction {index}")
            }
            Self::EmptyProgram => f.write_str("vsh 1.1 program contains no instructions"),
            Self::TooManyInstructions(n) => write!(
                f,
                "vsh 1.1 program has {n} instructions, exceeding limit of {MAX_VSH11_INSTRUCTIONS}"
            ),
        }
    }
}

impl std::error::Error for VshTranslateError {}

#[derive(Clone, Copy, Debug)]
struct SrcOperand {
    neg: bool,
    swz: u8,
    r_idx: u8,
    mux: u8,
}

#[derive(Clone, Copy, Debug)]
struct DecodedInsn {
    ilu: u8,
    mac: u8,
    const_idx: u8,
    v_reg: u8,
    a: SrcOperand,
    b: SrcOperand,
    c: SrcOperand,
    mac_mask: u8,
    ilu_mask: u8,
    r_addr: u8,
    output_mask: u8,
    output_bank: bool,
    o_addr: u16,
    a0x_rel: bool,
    ilu_to_out: bool,
    end: bool,
}

fn decode_insn(word: [u32; 4]) -> DecodedInsn {
    let w1 = word[1];
    let w2 = word[2];
    let w3 = word[3];

    let ilu = ((w1 >> 25) & 0x07) as u8;
    let mac = ((w1 >> 21) & 0x0F) as u8;
    let const_idx = ((w1 >> 13) & 0xFF) as u8;
    let v_reg = ((w1 >> 9) & 0x0F) as u8;

    let a = SrcOperand {
        neg: ((w1 >> 8) & 1) != 0,
        swz: (w1 & 0xFF) as u8,
        r_idx: ((w2 >> 28) & 0x0F) as u8,
        mux: ((w2 >> 26) & 0x03) as u8,
    };

    let b = SrcOperand {
        neg: ((w2 >> 25) & 1) != 0,
        swz: ((w2 >> 17) & 0xFF) as u8,
        r_idx: ((w2 >> 13) & 0x0F) as u8,
        mux: ((w2 >> 11) & 0x03) as u8,
    };

    let c_r = (((w2 & 0x03) << 2) | ((w3 >> 30) & 0x03)) as u8;
    let c = SrcOperand {
        neg: ((w2 >> 10) & 1) != 0,
        swz: ((w2 >> 2) & 0xFF) as u8,
        r_idx: c_r,
        mux: ((w3 >> 28) & 0x03) as u8,
    };

    let mac_mask = ((w3 >> 24) & 0x0F) as u8;
    let r_addr = ((w3 >> 20) & 0x0F) as u8;
    let ilu_mask = ((w3 >> 16) & 0x0F) as u8;
    let output_mask = ((w3 >> 12) & 0x0F) as u8;
    let output_bank = w3 & (1 << 11) != 0;
    let o_addr = ((w3 >> 3) & 0xff) as u16;
    let ilu_to_out = w3 & 4 != 0;
    let a0x_rel = w3 & 2 != 0;
    let end = (w3 & 1) != 0;

    DecodedInsn {
        ilu,
        mac,
        const_idx,
        v_reg,
        a,
        b,
        c,
        mac_mask,
        ilu_mask,
        r_addr,
        output_mask,
        output_bank,
        o_addr,
        a0x_rel,
        ilu_to_out,
        end,
    }
}

fn swizzle_str(swz: u8) -> String {
    const CH: [char; 4] = ['x', 'y', 'z', 'w'];
    let x = CH[((swz >> 6) & 3) as usize];
    let y = CH[((swz >> 4) & 3) as usize];
    let z = CH[((swz >> 2) & 3) as usize];
    let w = CH[(swz & 3) as usize];
    let mut s = String::with_capacity(4);
    s.push(x);
    s.push(y);
    s.push(z);
    s.push(w);
    s
}

fn format_src(src: SrcOperand, v_reg: u8, const_idx: u8, a0x_rel: bool) -> String {
    let base = match src.mux {
        1 => match src.r_idx {
            12 => "oPos".into(),
            r => format!("r{r}"),
        },
        2 => format!("v{v_reg}"),
        3 => {
            if a0x_rel {
                format!("uniforms.c[u32(clamp(a0x + {const_idx}, 0, 191))]")
            } else {
                let c = (const_idx as u32).min(191);
                format!("uniforms.c[{c}u]")
            }
        }
        _ => "vec4<f32>(0.0)".to_string(),
    };
    let swz = swizzle_str(src.swz);
    let expr = if src.mux == 0 {
        base
    } else {
        format!("{base}.{swz}")
    };
    if src.neg {
        format!("(-({expr}))")
    } else {
        expr
    }
}

fn output_reg_name(o_addr: u16) -> Option<&'static str> {
    match o_addr {
        0 => Some("oPos"),
        3 => Some("oD0"),
        4 => Some("oD1"),
        5 => Some("oFog"),
        9 => Some("oT0"),
        10 => Some("oT1"),
        11 => Some("oT2"),
        12 => Some("oT3"),
        _ => None,
    }
}

fn write_masked_assign(out: &mut String, dst: &str, val: &str, mask: u8) {
    if mask == 0 {
        return;
    }
    if mask == 0x0F {
        let _ = writeln!(out, "    {dst} = {val};");
        return;
    }
    if (mask & 0x08) != 0 {
        let _ = writeln!(out, "    {dst}.x = {val}.x;");
    }
    if (mask & 0x04) != 0 {
        let _ = writeln!(out, "    {dst}.y = {val}.y;");
    }
    if (mask & 0x02) != 0 {
        let _ = writeln!(out, "    {dst}.z = {val}.z;");
    }
    if (mask & 0x01) != 0 {
        let _ = writeln!(out, "    {dst}.w = {val}.w;");
    }
}

/// Translate an Xbox NV2A `vsh 1.1` vertex microcode stream into valid WGSL.
pub fn translate_xbox_vsh11_to_wgsl(insns: &[[u32; 4]]) -> Result<String, VshTranslateError> {
    translate(Some(insns), None, None)
}

/// Translate against the actual stream declaration. The reflection program
/// exports a 3D direction through the second set of texture coordinates.
pub fn translate_declared_vsh11(
    insns: &[[u32; 4]],
    layout: &VertexLayout,
) -> Result<String, VshTranslateError> {
    translate(Some(insns), Some(layout), None)
}

/// Route pretransformed diffuse color and UVs to a programmable pixel shader.
/// The caller converts pixel coordinates and RHW to a homogeneous position.
pub fn pretransformed_vertex_wgsl(layout: &VertexLayout) -> Result<String, VshTranslateError> {
    translate(None, Some(layout), None)
}

/// The XDK sprite programs produce screen XY, 24-bit Z and reciprocal W.
/// An XYZRHW stream without a program already has normalized depth.
/// Run the program before undoing the viewport to keep its pixel offsets.
pub fn translate_screen_vsh11(
    program: Option<&[[u32; 4]]>,
    layout: &VertexLayout,
    size: (u32, u32),
    stages: u8,
) -> Result<String, VshTranslateError> {
    translate(program, Some(layout), Some((size, stages)))
}

fn translate(
    program: Option<&[[u32; 4]]>,
    layout: Option<&VertexLayout>,
    screen: Option<((u32, u32), u8)>,
) -> Result<String, VshTranslateError> {
    let insns = program.unwrap_or_default();
    if program.is_some() && insns.is_empty() {
        return Err(VshTranslateError::EmptyProgram);
    }
    if insns.len() > MAX_VSH11_INSTRUCTIONS {
        return Err(VshTranslateError::TooManyInstructions(insns.len()));
    }

    let mut inputs = String::new();
    let mut unpack = String::new();
    let mut available = 0u16;
    if let Some(layout) = layout {
        for attr in &layout.attributes {
            let slot = match attr.location {
                0 => 0,
                1 => 2,
                2 => 3,
                3..=6 => attr.location + 6,
                7 => 4,
                8 => 5,
                _ => continue,
            };
            available |= 1 << slot;
            let (ty, expr) = match attr.format {
                VertexFormat::Float3 => ("vec3<f32>", format!("vec4<f32>(in.v{slot}, 1.0)")),
                VertexFormat::Float2 => ("vec2<f32>", format!("vec4<f32>(in.v{slot}, 0.0, 1.0)")),
                // BYTE4 blend weights are stored in component order.
                VertexFormat::Unorm8x4 if slot == 5 => ("vec4<f32>", format!("in.v{slot}")),
                VertexFormat::Unorm8x4 => ("vec4<f32>", format!("in.v{slot}.bgra")),
                VertexFormat::Float4 => ("vec4<f32>", format!("in.v{slot}")),
                VertexFormat::Uint if slot == 4 => ("u32", format!("unpack_offsets(in.v{slot})")),
                VertexFormat::Uint => ("u32", format!("unpack_normal(in.v{slot})")),
            };
            let _ = writeln!(inputs, "    @location({}) v{slot}: {ty},", attr.location);
            let _ = writeln!(unpack, "    let v{slot} = {expr};");
        }
    } else {
        for slot in 0..16 {
            let _ = writeln!(inputs, "    @location({slot}) v{slot}: vec4<f32>,");
            let _ = writeln!(unpack, "    let v{slot} = in.v{slot};");
        }
        available = u16::MAX;
    }
    // Keep the homogeneous divisor through interpolation. The texture
    // program decides whether to project, pass through or sample a cube.
    let (uv_type, swizzle, fog) = if layout.is_some() {
        ("vec4<f32>", "", "oFog.x")
    } else {
        ("vec2<f32>", ".xy", "clamp(oFog.x, 0.0, 1.0)")
    };
    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "// Generated by b3-gpu-bridge::vsh11 ({} instructions)",
        insns.len()
    );
    let _ = write!(
        out,
        r#"
struct VshUniforms {{
    c: array<vec4<f32>, 192>,
}};

@group(0) @binding(0) var<uniform> uniforms: VshUniforms;

struct VertexInput {{
{inputs}}};

struct VertexOutput {{
    @builtin(position) position: vec4<f32>,
    @location(0) color0: vec4<f32>,
    @location(1) color1: vec4<f32>,
    @location(2) uv0: {uv_type},
    @location(3) uv1: {uv_type},
    @location(4) uv2: vec2<f32>,
    @location(5) uv3: vec2<f32>,
    @location(6) fog_factor: f32,
}};

fn unpack_offsets(bits: u32) -> vec4<f32> {{
    let word = bitcast<i32>(bits);
    return vec4<f32>(f32(extractBits(word, 0u, 16u)), f32(extractBits(word, 16u, 16u)), 0.0, 1.0);
}}

fn unpack_normal(bits: u32) -> vec4<f32> {{
    let word = bitcast<i32>(bits);
    let n = vec3<f32>(f32(extractBits(word, 0u, 11u)) / 1023.0,
                      f32(extractBits(word, 11u, 11u)) / 1023.0,
                      f32(extractBits(word, 22u, 10u)) / 511.0);
    return vec4<f32>(max(n, vec3<f32>(-1.0)), 1.0);
}}

fn vsh_rcp(x: f32) -> f32 {{
    if abs(x) < 1e-12 {{
        return 0.0;
    }}
    return 1.0 / x;
}}

fn vsh_rcc(x: f32) -> f32 {{
    let r: f32 = vsh_rcp(x);
    return clamp(r, -1e12, 1e12);
}}

fn vsh_lit(v: vec4<f32>) -> vec4<f32> {{
    let power: f32 = clamp(v.w, -128.0, 128.0);
    let diff: f32 = max(v.x, 0.0);
    let spec: f32 = select(0.0, pow(max(v.y, 1e-6), power), v.x > 0.0 && v.y > 0.0);
    return vec4<f32>(1.0, diff, spec, 1.0);
}}

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {{
    var r0: vec4<f32> = vec4<f32>(0.0);
    var r1: vec4<f32> = vec4<f32>(0.0);
    var r2: vec4<f32> = vec4<f32>(0.0);
    var r3: vec4<f32> = vec4<f32>(0.0);
    var r4: vec4<f32> = vec4<f32>(0.0);
    var r5: vec4<f32> = vec4<f32>(0.0);
    var r6: vec4<f32> = vec4<f32>(0.0);
    var r7: vec4<f32> = vec4<f32>(0.0);
    var r8: vec4<f32> = vec4<f32>(0.0);
    var r9: vec4<f32> = vec4<f32>(0.0);
    var r10: vec4<f32> = vec4<f32>(0.0);
    var r11: vec4<f32> = vec4<f32>(0.0);
{unpack}

    var oPos: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    var oD0: vec4<f32> = vec4<f32>(1.0, 1.0, 1.0, 1.0);
    var oD1: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    var oFog: vec4<f32> = vec4<f32>(1.0, 1.0, 1.0, 1.0);
    var oT0: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    var oT1: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    var oT2: vec4<f32> = vec4<f32>(0.0);
    var oT3: vec4<f32> = vec4<f32>(0.0);
    var a0x: i32 = 0;

"#
    );

    if program.is_none() {
        for (slot, name) in [
            (0, "oPos"),
            (3, "oD0"),
            (9, "oT0"),
            (10, "oT1"),
            (11, "oT2"),
            (12, "oT3"),
        ] {
            if available & (1 << slot) != 0 {
                let _ = writeln!(out, "    {name} = v{slot};");
            }
        }
    }
    for (idx, raw) in insns.iter().enumerate() {
        let insn = decode_insn(*raw);
        // Some 32-byte sprites omit the last UV pair declared by the
        // shared program. A pure MOV to an unused texture output has no
        // effect. Keep rejecting a missing input if any consumer needs it.
        if let Some((_, stages)) = screen
            && (9..=12).contains(&insn.o_addr)
            && stages & (1 << (insn.o_addr - 9)) == 0
            && insn.output_bank
            && insn.output_mask != 0
            && insn.mac == 1
            && insn.mac_mask == 0
            && insn.ilu == 0
            && !insn.ilu_to_out
        {
            if insn.end {
                break;
            }
            continue;
        }
        let uses_a = insn.mac != 0;
        let uses_b = !matches!(insn.mac, 0 | 1 | 3 | 13);
        let uses_c = insn.ilu != 0 || matches!(insn.mac, 3 | 4);
        for (used, src) in [(uses_a, insn.a), (uses_b, insn.b), (uses_c, insn.c)] {
            if used && src.mux == 2 && available & (1 << insn.v_reg) == 0 {
                return Err(VshTranslateError::UnsupportedInput(insn.v_reg));
            }
            if used && src.mux == 1 && src.r_idx > 12 {
                return Err(VshTranslateError::UnsupportedInstruction(idx));
            }
        }
        if insn.mac > 13 || (insn.output_mask != 0 && !insn.output_bank) {
            return Err(VshTranslateError::UnsupportedInstruction(idx));
        }
        let sa = format_src(insn.a, insn.v_reg, insn.const_idx, insn.a0x_rel);
        let sb = format_src(insn.b, insn.v_reg, insn.const_idx, insn.a0x_rel);
        let sc = format_src(insn.c, insn.v_reg, insn.const_idx, insn.a0x_rel);

        let _ = writeln!(
            out,
            "    // insn {idx}: mac={} ilu={} c={} v={} a0x_rel={}",
            insn.mac, insn.ilu, insn.const_idx, insn.v_reg, insn.a0x_rel
        );

        // Phase 1: evaluate MAC and ILU into temporaries before committing any writes.
        let mac_tmp = format!("mac_out_{idx}");
        let mut mac_is_arl = false;
        let has_mac = insn.mac != 0;
        if has_mac {
            let mac_expr = match insn.mac {
                1 => sa.clone(),                                                       // MOV
                2 => format!("({sa} * {sb})"),                                         // MUL
                3 => format!("({sa} + {sc})"),                                         // ADD
                4 => format!("({sa} * {sb} + {sc})"),                                  // MAD
                5 => format!("vec4<f32>(dot(({sa}).xyz, ({sb}).xyz))"),                // DP3
                6 => format!("vec4<f32>(dot(({sa}).xyz, ({sb}).xyz) + ({sb}).w)"),     // DPH
                7 => format!("vec4<f32>(dot({sa}, {sb}))"),                            // DP4
                8 => format!(
                    "vec4<f32>(1.0, ({sa}).y * ({sb}).y, ({sa}).z, ({sb}).w)"
                ),                                                                     // DST
                9 => format!("min({sa}, {sb})"),                                       // MIN
                10 => format!("max({sa}, {sb})"),                                      // MAX
                11 => format!(
                    "vec4<f32>(select(0.0, 1.0, ({sa}).x < ({sb}).x), select(0.0, 1.0, ({sa}).y < ({sb}).y), select(0.0, 1.0, ({sa}).z < ({sb}).z), select(0.0, 1.0, ({sa}).w < ({sb}).w))"
                ),                                                                     // SLT
                12 => format!(
                    "vec4<f32>(select(0.0, 1.0, ({sa}).x >= ({sb}).x), select(0.0, 1.0, ({sa}).y >= ({sb}).y), select(0.0, 1.0, ({sa}).z >= ({sb}).z), select(0.0, 1.0, ({sa}).w >= ({sb}).w))"
                ),                                                                     // SGE
                13 => {
                    mac_is_arl = true;
                    format!("vec4<f32>(floor(({sa}).x))")
                }                                                                      // ARL
                _ => "vec4<f32>(0.0)".to_string(),
            };
            let _ = writeln!(out, "    let {mac_tmp}: vec4<f32> = {mac_expr};");
        }

        let ilu_tmp = format!("ilu_out_{idx}");
        let has_ilu = insn.ilu != 0;
        if has_ilu {
            let ilu_expr = match insn.ilu {
                1 => sc.clone(),                                                      // MOV
                2 => format!("vec4<f32>(vsh_rcp(({sc}).x))"),                         // RCP
                3 => format!("vec4<f32>(vsh_rcc(({sc}).x))"),                         // RCC
                4 => format!("vec4<f32>(inverseSqrt(max(abs(({sc}).x), 1e-12)))"),    // RSQ
                5 => format!(
                    "vec4<f32>(exp2(floor(({sc}).x)), ({sc}).x - floor(({sc}).x), exp2(({sc}).x), 1.0)"
                ),                                                                    // EXP
                6 => format!(
                    "vec4<f32>(floor(log2(max(abs(({sc}).x), 1e-12))), max(abs(({sc}).x), 1e-12) / exp2(floor(log2(max(abs(({sc}).x), 1e-12)))), log2(max(abs(({sc}).x), 1e-12)), 1.0)"
                ),                                                                    // LOG
                7 => format!("vsh_lit({sc})"),                                        // LIT
                _ => "vec4<f32>(0.0)".to_string(),
            };
            let _ = writeln!(out, "    let {ilu_tmp}: vec4<f32> = {ilu_expr};");
        }

        // The temporary destinations and the output port have independent
        // masks. A paired ILU always writes its temporary result to r1.
        if has_mac && mac_is_arl {
            let _ = writeln!(out, "    a0x = i32({mac_tmp}.x);");
        } else if has_mac && insn.mac_mask != 0 && !(has_ilu && insn.r_addr == 1) {
            if insn.r_addr > 11 {
                return Err(VshTranslateError::UnsupportedInstruction(idx));
            }
            write_masked_assign(
                &mut out,
                &format!("r{}", insn.r_addr),
                &mac_tmp,
                insn.mac_mask,
            );
        }
        if has_ilu && insn.ilu_mask != 0 {
            let reg = if has_mac { 1 } else { insn.r_addr };
            if reg > 11 {
                return Err(VshTranslateError::UnsupportedInstruction(idx));
            }
            write_masked_assign(&mut out, &format!("r{reg}"), &ilu_tmp, insn.ilu_mask);
        }
        if insn.output_mask != 0 {
            let Some(dst) = output_reg_name(insn.o_addr) else {
                return Err(VshTranslateError::UnsupportedInstruction(idx));
            };
            if (insn.ilu_to_out && !has_ilu) || (!insn.ilu_to_out && !has_mac) {
                return Err(VshTranslateError::UnsupportedInstruction(idx));
            }
            // The XDK appends screen scale and perspective divide using
            // r12 (oPos), c58 and c59. The host rasterizer needs clip space.
            let viewport = layout.is_some()
                && insn.o_addr == 0
                && !insn.ilu_to_out
                && insn.a.mux == 1
                && insn.a.r_idx == 12
                && matches!((insn.mac, insn.const_idx), (2, 58) | (4, 59));
            if !viewport {
                let expr = if insn.ilu_to_out { &ilu_tmp } else { &mac_tmp };
                write_masked_assign(&mut out, dst, expr, insn.output_mask);
            }
        }
        if insn.end {
            break;
        }
    }

    if let Some(((w, h), _)) = screen {
        let z_max = if program.is_some() { 16_777_215 } else { 1 };
        let _ = writeln!(
            out,
            r#"
    let clip_w = vsh_rcp(oPos.w);
    oPos = vec4<f32>(oPos.x * (2.0 / {w}.0) - 1.0,
                     1.0 - oPos.y * (2.0 / {h}.0),
                     oPos.z / {z_max}.0, 1.0) * clip_w;"#,
            w = w.max(1),
            h = h.max(1)
        );
    }
    let _ = write!(
        out,
        r#"
    var out: VertexOutput;
    out.position = oPos;
    out.color0 = clamp(oD0, vec4<f32>(0.0), vec4<f32>(1.0));
    out.color1 = clamp(oD1, vec4<f32>(0.0), vec4<f32>(1.0));
    out.uv0 = oT0{swizzle};
    out.uv1 = oT1{swizzle};
    out.uv2 = oT2.xy;
    out.uv3 = oT3.xy;
    out.fog_factor = {fog};
    return out;
}}
"#
    );

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SWZ_XYZW: u8 = 0b00_01_10_11;

    #[allow(clippy::too_many_arguments)]
    const fn encode_vsh11(
        ilu: u8,
        mac: u8,
        const_idx: u8,
        v_reg: u8,
        a_mux: u8,
        a_r: u8,
        a_swz: u8,
        a_neg: bool,
        b_mux: u8,
        b_r: u8,
        b_swz: u8,
        b_neg: bool,
        c_mux: u8,
        c_r: u8,
        c_swz: u8,
        c_neg: bool,
        mac_mask: u8,
        ilu_mask: u8,
        r_addr: u8,
        out_mux: bool,
        o_addr: u16,
        a0x_rel: bool,
        ilu_to_out: bool,
        end: bool,
    ) -> [u32; 4] {
        let w1 = ((ilu as u32 & 0x7) << 25)
            | ((mac as u32 & 0xF) << 21)
            | ((const_idx as u32) << 13)
            | ((v_reg as u32 & 0xF) << 9)
            | ((a_neg as u32) << 8)
            | (a_swz as u32);
        let w2 = ((a_r as u32 & 0xF) << 28)
            | ((a_mux as u32 & 0x3) << 26)
            | ((b_neg as u32) << 25)
            | ((b_swz as u32) << 17)
            | ((b_r as u32 & 0xF) << 13)
            | ((b_mux as u32 & 0x3) << 11)
            | ((c_neg as u32) << 10)
            | ((c_swz as u32) << 2)
            | (((c_r as u32) >> 2) & 0x3);
        let w3 = ((c_r as u32 & 0x3) << 30)
            | ((c_mux as u32 & 0x3) << 28)
            | ((mac_mask as u32 & 0xF) << if out_mux { 12 } else { 24 })
            | ((r_addr as u32 & 0xF) << 20)
            | ((ilu_mask as u32 & 0xF) << 16)
            | ((out_mux as u32) << 11)
            | ((o_addr as u32 & 0xff) << 3)
            | ((ilu_to_out as u32) << 2)
            | ((a0x_rel as u32) << 1)
            | (end as u32);
        [0, w1, w2, w3]
    }

    // Sample dual-issue vertex shader:
    // 0: arl a0.x, v3.x
    // 1: dp4 oPos.x, v0, c[a0.x + 4]  +  rsq r1.w, v2.x  (dual-issue!)
    // 2: dp4 oPos.y, v0, c[a0.x + 5]
    // 3: dp4 oPos.z, v0, c[a0.x + 6]
    // 4: dp4 oPos.w, v0, c[a0.x + 7]  (end)
    const SAMPLE_CAR_VSH11: [[u32; 4]; 5] = [
        encode_vsh11(
            0, 13, 0, 3, 2, 0, 0x00, false, 0, 0, SWZ_XYZW, false, 0, 0, SWZ_XYZW, false, 0x0,
            0x0, 0, false, 0, false, false, false,
        ),
        encode_vsh11(
            4, 7, 4, 0, 2, 0, SWZ_XYZW, false, 3, 0, SWZ_XYZW, false, 2, 0, SWZ_XYZW, false, 0x8,
            0x1, 1, true, 0, true, false, false,
        ),
        encode_vsh11(
            0, 7, 5, 0, 2, 0, SWZ_XYZW, false, 3, 0, SWZ_XYZW, false, 0, 0, SWZ_XYZW, false, 0x4,
            0x0, 0, true, 0, true, false, false,
        ),
        encode_vsh11(
            0, 7, 6, 0, 2, 0, SWZ_XYZW, false, 3, 0, SWZ_XYZW, false, 0, 0, SWZ_XYZW, false, 0x2,
            0x0, 0, true, 0, true, false, false,
        ),
        encode_vsh11(
            0, 7, 7, 0, 2, 0, SWZ_XYZW, false, 3, 0, SWZ_XYZW, false, 0, 0, SWZ_XYZW, false, 0x1,
            0x0, 0, true, 0, true, false, true,
        ),
    ];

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

    #[test]
    fn translates_vsh11_dual_issue_and_nv097_combiners_to_valid_naga_wgsl() {
        let wgsl_vs = translate_xbox_vsh11_to_wgsl(&SAMPLE_CAR_VSH11).unwrap();
        assert!(wgsl_vs.contains("a0x = i32("));
        assert!(wgsl_vs.contains("inverseSqrt("));
        assert!(wgsl_vs.contains("uniforms.c[u32(clamp(a0x + 4, 0, 191))]"));
        assert!(wgsl_vs.contains("let mac_out_1: vec4<f32> ="));
        assert!(wgsl_vs.contains("let ilu_out_1: vec4<f32> ="));
        validate_wgsl(&wgsl_vs);
    }

    #[test]
    fn declared_slots_decode_normals_and_keep_clip_space_before_viewport() {
        use b3_platform::gpu::VertexAttribute;
        let layout = VertexLayout {
            stride: 28,
            attributes: vec![
                VertexAttribute {
                    location: 0,
                    offset: 0,
                    format: VertexFormat::Float3,
                },
                VertexAttribute {
                    location: 1,
                    offset: 12,
                    format: VertexFormat::Uint,
                },
                VertexAttribute {
                    location: 2,
                    offset: 16,
                    format: VertexFormat::Unorm8x4,
                },
                VertexAttribute {
                    location: 3,
                    offset: 20,
                    format: VertexFormat::Float2,
                },
            ],
        };
        let mut program = SAMPLE_CAR_VSH11.to_vec();
        program.last_mut().unwrap()[3] &= !1;
        // MUL oPos.xyz, r12, c58 paired with RCC r1.x, r12.w
        program.push(encode_vsh11(
            3, 2, 58, 0, 1, 12, SWZ_XYZW, false, 3, 0, SWZ_XYZW, false, 1, 12, 0xff, false, 0xe, 8,
            0, true, 0, false, false, false,
        ));
        program.push(encode_vsh11(
            0, 4, 59, 0, 1, 12, SWZ_XYZW, false, 1, 1, 0, false, 3, 0, SWZ_XYZW, false, 0xe, 0, 0,
            true, 0, false, false, true,
        ));
        let source = translate_declared_vsh11(&program, &layout).unwrap();
        for expected in [
            "@location(1) v2: u32",
            "unpack_normal(in.v2)",
            "in.v3.bgra",
            "@location(3) uv1: vec4<f32>",
            "out.uv1 = oT1;",
            "oPos.x = mac_out_1.x",
            "oPos.w = mac_out_4.w",
            "r1.w = ilu_out_1.w",
            "r1.x = ilu_out_5.x",
            "oPos.wwww",
        ] {
            assert!(source.contains(expected), "missing {expected}");
        }
        assert!(!source.contains("oPos.x = mac_out_5"));
        assert!(!source.contains("oPos.x = mac_out_6"));
        validate_wgsl(&source);
        let mut missing = layout;
        missing.attributes.retain(|a| a.location != 2);
        assert_eq!(
            translate_declared_vsh11(&program, &missing),
            Err(VshTranslateError::UnsupportedInput(3))
        );
    }

    #[test]
    fn screen_program_keeps_pixel_offsets_and_can_omit_an_unused_uv() {
        use b3_platform::gpu::VertexAttribute;
        let mov = |v, o, end| {
            encode_vsh11(
                0, 1, 0, v, 2, 0, SWZ_XYZW, false, 0, 0, SWZ_XYZW, false, 0, 0, SWZ_XYZW, false,
                15, 0, 0, true, o, false, false, end,
            )
        };
        let layout = VertexLayout {
            stride: 32,
            attributes: vec![VertexAttribute {
                location: 0,
                offset: 0,
                format: VertexFormat::Float4,
            }],
        };
        let code = [mov(10, 10, false), mov(0, 0, true)];
        let source = translate_screen_vsh11(Some(&code), &layout, (640, 480), 1).unwrap();
        validate_wgsl(&source);
        assert!(source.contains("oPos.x * (2.0 / 640.0)"));
        assert!(source.contains("oPos.z / 16777215.0"));
        assert!(!source.contains("let v10"));
        assert_eq!(
            translate_screen_vsh11(Some(&code), &layout, (640, 480), 3),
            Err(VshTranslateError::UnsupportedInput(10))
        );
        let fixed = translate_screen_vsh11(None, &layout, (320, 240), 1).unwrap();
        validate_wgsl(&fixed);
        assert!(fixed.contains("1.0 - oPos.y * (2.0 / 240.0)"));
        assert!(fixed.contains("oPos.z / 1.0"));
    }

    #[test]
    fn damage_program_can_index_blend_matrices_with_unswapped_weights() {
        use b3_platform::gpu::VertexAttribute;
        let layout = VertexLayout {
            stride: 32,
            attributes: vec![
                VertexAttribute {
                    location: 0,
                    offset: 0,
                    format: VertexFormat::Float3,
                },
                VertexAttribute {
                    location: 7,
                    offset: 24,
                    format: VertexFormat::Uint,
                },
                VertexAttribute {
                    location: 8,
                    offset: 28,
                    format: VertexFormat::Unorm8x4,
                },
            ],
        };
        let program = [
            encode_vsh11(
                0, 13, 0, 4, 2, 0, 0, false, 0, 0, 0, false, 0, 0, 0, false, 0, 0, 0, false, 0,
                false, false, false,
            ),
            encode_vsh11(
                0, 2, 167, 5, 2, 0, 0, false, 3, 0, SWZ_XYZW, false, 0, 0, 0, false, 0xf, 0, 6,
                false, 0, true, false, true,
            ),
        ];
        let wgsl = translate_declared_vsh11(&program, &layout).unwrap();
        assert!(wgsl.contains("unpack_offsets(in.v4)"));
        assert!(wgsl.contains("let v5 = in.v5;"));
        assert!(wgsl.contains("clamp(a0x + 167, 0, 191)"));
        validate_wgsl(&wgsl);
    }

    #[test]
    fn dual_issue_uses_independent_temporary_and_output_masks() {
        // DP4 r3.x, r2, c96 paired with MOV oT0, v9.
        let mut op = encode_vsh11(
            1, 7, 96, 9, 1, 2, SWZ_XYZW, false, 3, 0, SWZ_XYZW, false, 2, 0, SWZ_XYZW, false, 0xf,
            0, 3, true, 9, false, true, true,
        );
        op[3] |= 8 << 24;
        let source = translate_xbox_vsh11_to_wgsl(&[op]).unwrap();
        assert!(source.contains("r3.x = mac_out_0.x"));
        assert!(!source.contains("r3.y = mac_out_0.y"));
        assert!(source.contains("oT0 = ilu_out_0;"));
        validate_wgsl(&source);
    }

    #[test]
    fn rejects_empty_and_oversized_vsh11_programs() {
        assert_eq!(
            translate_xbox_vsh11_to_wgsl(&[]),
            Err(VshTranslateError::EmptyProgram)
        );
        let too_big = vec![[0u32; 4]; MAX_VSH11_INSTRUCTIONS + 1];
        assert_eq!(
            translate_xbox_vsh11_to_wgsl(&too_big),
            Err(VshTranslateError::TooManyInstructions(
                MAX_VSH11_INSTRUCTIONS + 1
            ))
        );
    }
}
