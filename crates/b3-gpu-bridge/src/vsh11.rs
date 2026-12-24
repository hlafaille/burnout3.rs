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
//! - `w3[23:20]`: `ilu_mask` (x=8, y=4, z=2, w=1)
//! - `w3[19:16]`: `r_addr` (destination temp register `r0..r12`)
//! - `w3[15]`:    `out_mux` (0=temp `r[r_addr]`, 1=output `o[o_addr]`)
//! - `w3[14:3]`:  `o_addr` (output register index)
//! - `w3[2]`:     `a0x_rel` (1 = index constant bank as `c[a0.x + const_idx]`)
//! - `w3[1]`:     `ilu_to_out` (if 1, ILU writes to `o[o_addr]`; else to `r[r_addr]`)
//! - `w3[0]`:     `end` (final instruction in program)

use std::fmt::{self, Write};

/// Maximum instruction count supported by Xbox NV2A vertex shader memory.
pub const MAX_VSH11_INSTRUCTIONS: usize = 136;

/// Errors returned by [`translate_xbox_vsh11_to_wgsl`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VshTranslateError {
    EmptyProgram,
    TooManyInstructions(usize),
}

impl fmt::Display for VshTranslateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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
    out_mux: bool,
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
    let ilu_mask = ((w3 >> 20) & 0x0F) as u8;
    let r_addr = ((w3 >> 16) & 0x0F) as u8;
    let out_mux = ((w3 >> 15) & 1) != 0;
    let o_addr = ((w3 >> 3) & 0x0FFF) as u16;
    let a0x_rel = ((w3 >> 2) & 1) != 0;
    let ilu_to_out = ((w3 >> 1) & 1) != 0;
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
        out_mux,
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
        1 => {
            let r = src.r_idx.min(12);
            format!("r{r}")
        }
        2 => format!("in.v{v_reg}"),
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
    if insns.is_empty() {
        return Err(VshTranslateError::EmptyProgram);
    }
    if insns.len() > MAX_VSH11_INSTRUCTIONS {
        return Err(VshTranslateError::TooManyInstructions(insns.len()));
    }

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
    @location(0) v0: vec4<f32>,
    @location(1) v1: vec4<f32>,
    @location(2) v2: vec4<f32>,
    @location(3) v3: vec4<f32>,
    @location(4) v4: vec4<f32>,
    @location(5) v5: vec4<f32>,
    @location(6) v6: vec4<f32>,
    @location(7) v7: vec4<f32>,
    @location(8) v8: vec4<f32>,
    @location(9) v9: vec4<f32>,
    @location(10) v10: vec4<f32>,
    @location(11) v11: vec4<f32>,
    @location(12) v12: vec4<f32>,
    @location(13) v13: vec4<f32>,
    @location(14) v14: vec4<f32>,
    @location(15) v15: vec4<f32>,
}};

struct VertexOutput {{
    @builtin(position) position: vec4<f32>,
    @location(0) color0: vec4<f32>,
    @location(1) color1: vec4<f32>,
    @location(2) uv0: vec2<f32>,
    @location(3) uv1: vec2<f32>,
    @location(4) uv2: vec2<f32>,
    @location(5) uv3: vec2<f32>,
    @location(6) fog_factor: f32,
}};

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
    var r12: vec4<f32> = vec4<f32>(0.0);

    var oPos: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    var oD0: vec4<f32> = vec4<f32>(1.0, 1.0, 1.0, 1.0);
    var oD1: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    var oFog: vec4<f32> = vec4<f32>(1.0, 1.0, 1.0, 1.0);
    var oT0: vec4<f32> = vec4<f32>(0.0);
    var oT1: vec4<f32> = vec4<f32>(0.0);
    var oT2: vec4<f32> = vec4<f32>(0.0);
    var oT3: vec4<f32> = vec4<f32>(0.0);
    var a0x: i32 = 0;

"#
    );

    for (idx, raw) in insns.iter().enumerate() {
        let insn = decode_insn(*raw);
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

        // Phase 2: commit MAC and ILU writes.
        if has_mac {
            if mac_is_arl {
                let _ = writeln!(out, "    a0x = i32({mac_tmp}.x);");
            } else if insn.out_mux {
                if let Some(dst) = output_reg_name(insn.o_addr) {
                    write_masked_assign(&mut out, dst, &mac_tmp, insn.mac_mask);
                }
            } else {
                let r = insn.r_addr.min(12);
                let dst = format!("r{r}");
                write_masked_assign(&mut out, &dst, &mac_tmp, insn.mac_mask);
            }
        }

        if has_ilu {
            if insn.ilu_to_out {
                if let Some(dst) = output_reg_name(insn.o_addr) {
                    write_masked_assign(&mut out, dst, &ilu_tmp, insn.ilu_mask);
                }
            } else {
                let r = insn.r_addr.min(12);
                let dst = format!("r{r}");
                write_masked_assign(&mut out, &dst, &ilu_tmp, insn.ilu_mask);
            }
        }

        if insn.end {
            break;
        }
    }

    let _ = write!(
        out,
        r#"
    var out: VertexOutput;
    out.position = oPos;
    out.color0 = oD0;
    out.color1 = oD1;
    out.uv0 = oT0.xy;
    out.uv1 = oT1.xy;
    out.uv2 = oT2.xy;
    out.uv3 = oT3.xy;
    out.fog_factor = clamp(oFog.x, 0.0, 1.0);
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
            | ((mac_mask as u32 & 0xF) << 24)
            | ((ilu_mask as u32 & 0xF) << 20)
            | ((r_addr as u32 & 0xF) << 16)
            | ((out_mux as u32) << 15)
            | ((o_addr as u32 & 0xFFF) << 3)
            | ((a0x_rel as u32) << 2)
            | ((ilu_to_out as u32) << 1)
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
