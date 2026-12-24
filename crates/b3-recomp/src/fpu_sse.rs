//! x87 FPU and SSE1 instruction lowering for `b3-recomp`.

use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};

use crate::lifter::{effective_addr_expr, is_fs_override, read_mem_expr, write_mem_stmt};

/// Attempts to lower an x87 FPU or SSE1 instruction to Rust source code.
///
/// Returns `Ok(Some(stmt))` when handled, or `Ok(None)` when the mnemonic is not
/// an x87/SSE1 instruction handled by this module.
pub fn lower_fpu_or_sse(insn: &Instruction) -> Option<String> {
    match insn.mnemonic() {
        // --- x87 load / store ---
        Mnemonic::Wait | Mnemonic::Sfence | Mnemonic::Lfence | Mnemonic::Mfence => {
            Some("// sync".to_string())
        }
        Mnemonic::Ffree | Mnemonic::Ffreep => Some("// ffree".to_string()),
        Mnemonic::Fincstp => Some("ctx.fpu.top = ctx.fpu.top.wrapping_add(1) & 7;".to_string()),
        Mnemonic::Fdecstp => Some("ctx.fpu.top = ctx.fpu.top.wrapping_sub(1) & 7;".to_string()),
        Mnemonic::Stmxcsr => {
            let addr = effective_addr_expr(insn);
            let fs = is_fs_override(insn);
            Some(write_mem_stmt(&addr, 32, fs, "ctx.mxcsr"))
        }
        Mnemonic::Ldmxcsr => {
            let addr = effective_addr_expr(insn);
            let fs = is_fs_override(insn);
            let val = read_mem_expr(&addr, 32, fs);
            Some(format!("ctx.mxcsr = {val};"))
        }
        Mnemonic::Emms => Some("// emms".to_string()),
        Mnemonic::Prefetchnta
        | Mnemonic::Prefetcht0
        | Mnemonic::Prefetcht1
        | Mnemonic::Prefetcht2 => Some("// prefetch".to_string()),
        Mnemonic::Fld => Some(lower_fld(insn)),
        Mnemonic::Fldz => Some("ctx.fpu.push(0.0);".to_string()),
        Mnemonic::Fld1 => Some("ctx.fpu.push(1.0);".to_string()),
        Mnemonic::Fldlg2 => Some("ctx.fpu.push(core::f64::consts::LOG10_2);".to_string()),
        Mnemonic::Fldln2 => Some("ctx.fpu.push(core::f64::consts::LN_2);".to_string()),
        Mnemonic::Fldl2e => Some("ctx.fpu.push(core::f64::consts::LOG2_E);".to_string()),
        Mnemonic::Fldl2t => Some("ctx.fpu.push(core::f64::consts::LOG2_10);".to_string()),
        Mnemonic::Fldpi => Some("ctx.fpu.push(core::f64::consts::PI);".to_string()),
        Mnemonic::Fild => Some(lower_fild(insn)),
        Mnemonic::Fst => Some(lower_fst(insn, false)),
        Mnemonic::Fstp => Some(lower_fst(insn, true)),
        Mnemonic::Fist => Some(lower_fist(insn, false)),
        Mnemonic::Fistp => Some(lower_fist(insn, true)),

        // --- x87 arithmetic ---
        Mnemonic::Fadd => Some(lower_fpu_binop(insn, "+", false, false)),
        Mnemonic::Faddp => Some(lower_fpu_binop(insn, "+", true, false)),
        Mnemonic::Fsub => Some(lower_fpu_binop(insn, "-", false, false)),
        Mnemonic::Fsubp => Some(lower_fpu_binop(insn, "-", true, false)),
        Mnemonic::Fsubr => Some(lower_fpu_binop(insn, "-", false, true)),
        Mnemonic::Fsubrp => Some(lower_fpu_binop(insn, "-", true, true)),
        Mnemonic::Fmul => Some(lower_fpu_binop(insn, "*", false, false)),
        Mnemonic::Fmulp => Some(lower_fpu_binop(insn, "*", true, false)),
        Mnemonic::Fdiv => Some(lower_fpu_binop(insn, "/", false, false)),
        Mnemonic::Fdivp => Some(lower_fpu_binop(insn, "/", true, false)),
        Mnemonic::Fdivr => Some(lower_fpu_binop(insn, "/", false, true)),
        Mnemonic::Fdivrp => Some(lower_fpu_binop(insn, "/", true, true)),
        Mnemonic::Fiadd => Some(lower_fpu_int_binop(insn, "+", false)),
        Mnemonic::Fisub => Some(lower_fpu_int_binop(insn, "-", false)),
        Mnemonic::Fisubr => Some(lower_fpu_int_binop(insn, "-", true)),
        Mnemonic::Fimul => Some(lower_fpu_int_binop(insn, "*", false)),
        Mnemonic::Fidiv => Some(lower_fpu_int_binop(insn, "/", false)),
        Mnemonic::Fidivr => Some(lower_fpu_int_binop(insn, "/", true)),

        // --- x87 unary / transcendental ---
        Mnemonic::Fchs => Some("{ let _v = ctx.fpu.st(0); ctx.fpu.set_st(0, -_v); }".to_string()),
        Mnemonic::Fabs => {
            Some("{ let _v = ctx.fpu.st(0); ctx.fpu.set_st(0, _v.abs()); }".to_string())
        }
        Mnemonic::Fsqrt => {
            Some("{ let _v = ctx.fpu.st(0); ctx.fpu.set_st(0, _v.sqrt()); }".to_string())
        }
        Mnemonic::Fsin => {
            Some("{ let _v = ctx.fpu.st(0); ctx.fpu.set_st(0, _v.sin()); }".to_string())
        }
        Mnemonic::Fcos => {
            Some("{ let _v = ctx.fpu.st(0); ctx.fpu.set_st(0, _v.cos()); }".to_string())
        }
        Mnemonic::Fpatan => Some(
            "{ let _x = ctx.fpu.pop(); let _y = ctx.fpu.st(0); ctx.fpu.set_st(0, _y.atan2(_x)); }"
                .to_string(),
        ),
        Mnemonic::Fyl2x => Some(
            "{ let _x = ctx.fpu.pop(); let _y = ctx.fpu.st(0); ctx.fpu.set_st(0, _y * _x.log2()); }"
                .to_string(),
        ),
        Mnemonic::Fyl2xp1 => Some(
            "{ let _x = ctx.fpu.pop(); let _y = ctx.fpu.st(0); ctx.fpu.set_st(0, _y * (1.0 + _x).log2()); }"
                .to_string(),
        ),
        Mnemonic::F2xm1 => Some(
            "{ let _v = ctx.fpu.st(0); ctx.fpu.set_st(0, _v.exp2() - 1.0); }".to_string(),
        ),
        Mnemonic::Frndint => Some(
            "{ let _v = ctx.fpu.st(0); ctx.fpu.set_st(0, _v.round()); }".to_string(),
        ),
        Mnemonic::Fscale => Some(
            "{ let _s = ctx.fpu.st(1).trunc() as i32; let _v = ctx.fpu.st(0); ctx.fpu.set_st(0, _v * 2.0_f64.powi(_s)); }"
                .to_string(),
        ),
        Mnemonic::Fptan => Some(
            "{ let _v = ctx.fpu.st(0); ctx.fpu.set_st(0, _v.tan()); ctx.fpu.push(1.0); }"
                .to_string(),
        ),
        Mnemonic::Fsincos => Some(
            "{ let _v = ctx.fpu.st(0); ctx.fpu.set_st(0, _v.sin()); ctx.fpu.push(_v.cos()); }"
                .to_string(),
        ),
        Mnemonic::Fprem | Mnemonic::Fprem1 => Some(
            "{ let _a = ctx.fpu.st(0); let _b = ctx.fpu.st(1); ctx.fpu.set_st(0, _a % _b); }"
                .to_string(),
        ),
        Mnemonic::Ftst => Some(
            "{ let _a = ctx.fpu.st(0); ctx.fpu.compare(_a, 0.0); }".to_string(),
        ),
        Mnemonic::Fxam => Some(
            "{ let _a = ctx.fpu.st(0); ctx.fpu.compare(_a, 0.0); }".to_string(),
        ),
        Mnemonic::Fxtract => Some(
            "{ let _v = ctx.fpu.st(0); let _e = if _v == 0.0 { 0.0 } else { _v.abs().log2().floor() }; let _m = if _v == 0.0 { 0.0 } else { _v / 2.0_f64.powf(_e) }; ctx.fpu.set_st(0, _e); ctx.fpu.push(_m); }"
                .to_string(),
        ),
        Mnemonic::Fcmovb => Some(lower_fcmov(insn, "ctx.cf")),
        Mnemonic::Fcmove => Some(lower_fcmov(insn, "ctx.zf")),
        Mnemonic::Fcmovbe => Some(lower_fcmov(insn, "ctx.cf || ctx.zf")),
        Mnemonic::Fcmovu => Some(lower_fcmov(insn, "ctx.pf")),
        Mnemonic::Fcmovnb => Some(lower_fcmov(insn, "!ctx.cf")),
        Mnemonic::Fcmovne => Some(lower_fcmov(insn, "!ctx.zf")),
        Mnemonic::Fcmovnbe => Some(lower_fcmov(insn, "!ctx.cf && !ctx.zf")),
        Mnemonic::Fcmovnu => Some(lower_fcmov(insn, "!ctx.pf")),

        // --- x87 compare / control / stack ---
        Mnemonic::Fcom | Mnemonic::Fucom => Some(lower_fcom(insn, 0)),
        Mnemonic::Fcomp | Mnemonic::Fucomp => Some(lower_fcom(insn, 1)),
        Mnemonic::Fcompp | Mnemonic::Fucompp => Some(
            "{ let _a = ctx.fpu.st(0); let _b = ctx.fpu.st(1); ctx.fpu.compare(_a, _b); ctx.fpu.pop(); ctx.fpu.pop(); }"
                .to_string(),
        ),
        Mnemonic::Ficom => Some(lower_ficom(insn, 0)),
        Mnemonic::Ficomp => Some(lower_ficom(insn, 1)),
        Mnemonic::Fcomi | Mnemonic::Fucomi => Some(lower_fcomi(insn, false)),
        Mnemonic::Fcomip | Mnemonic::Fucomip => Some(lower_fcomi(insn, true)),
        Mnemonic::Fnclex | Mnemonic::Fclex => Some("ctx.fpu.status_word &= 0x7F00;".to_string()),
        Mnemonic::Fninit | Mnemonic::Finit => Some("ctx.fpu = Default::default();".to_string()),
        Mnemonic::Fnstsw | Mnemonic::Fstsw => Some(lower_fnstsw(insn)),
        Mnemonic::Fldcw => {
            let addr = effective_addr_expr(insn);
            let fs = is_fs_override(insn);
            let val = read_mem_expr(&addr, 16, fs);
            Some(format!("ctx.fpu.control_word = {val};"))
        }
        Mnemonic::Fnstcw | Mnemonic::Fstcw => {
            let addr = effective_addr_expr(insn);
            let fs = is_fs_override(insn);
            let st = write_mem_stmt(&addr, 16, fs, "ctx.fpu.control_word");
            Some(st)
        }
        Mnemonic::Fxch => {
            let idx = if insn.op_count() >= 1 && insn.op0_kind() == OpKind::Register {
                st_index(insn.op0_register())
            } else {
                1
            };
            Some(format!(
                "{{ let _a = ctx.fpu.st(0); let _b = ctx.fpu.st({idx}); ctx.fpu.set_st(0, _b); ctx.fpu.set_st({idx}, _a); }}"
            ))
        }

        // --- SSE1 data movement ---
        Mnemonic::Movaps | Mnemonic::Movups => Some(lower_movps(insn)),
        Mnemonic::Movss => Some(lower_movss(insn)),
        Mnemonic::Movlps => Some(lower_movlps(insn)),
        Mnemonic::Movhps => Some(lower_movhps(insn)),
        Mnemonic::Movlhps => Some(lower_movlhps(insn)),
        Mnemonic::Movhlps => Some(lower_movhlps(insn)),

        // --- SSE1 packed arithmetic ---
        Mnemonic::Addps => Some(lower_ps_binop(insn, |a, b| format!("{a} + {b}"))),
        Mnemonic::Subps => Some(lower_ps_binop(insn, |a, b| format!("{a} - {b}"))),
        Mnemonic::Mulps => Some(lower_ps_binop(insn, |a, b| format!("{a} * {b}"))),
        Mnemonic::Divps => Some(lower_ps_binop(insn, |a, b| format!("{a} / {b}"))),
        Mnemonic::Maxps => Some(lower_ps_binop(insn, |a, b| {
            format!("if {a} > {b} {{ {a} }} else {{ {b} }}")
        })),
        Mnemonic::Minps => Some(lower_ps_binop(insn, |a, b| {
            format!("if {a} < {b} {{ {a} }} else {{ {b} }}")
        })),

        // --- SSE1 scalar arithmetic ---
        Mnemonic::Addss => Some(lower_ss_binop(insn, |a, b| format!("{a} + {b}"))),
        Mnemonic::Subss => Some(lower_ss_binop(insn, |a, b| format!("{a} - {b}"))),
        Mnemonic::Mulss => Some(lower_ss_binop(insn, |a, b| format!("{a} * {b}"))),
        Mnemonic::Divss => Some(lower_ss_binop(insn, |a, b| format!("{a} / {b}"))),
        Mnemonic::Maxss => Some(lower_ss_binop(insn, |a, b| {
            format!("if {a} > {b} {{ {a} }} else {{ {b} }}")
        })),
        Mnemonic::Minss => Some(lower_ss_binop(insn, |a, b| {
            format!("if {a} < {b} {{ {a} }} else {{ {b} }}")
        })),

        // --- SSE1 approximations ---
        Mnemonic::Rcpps => Some(lower_ps_unary(insn, |a| format!("1.0_f32 / {a}"))),
        Mnemonic::Rsqrtps => Some(lower_ps_unary(insn, |a| format!("1.0_f32 / {a}.sqrt()"))),
        Mnemonic::Sqrtps => Some(lower_ps_unary(insn, |a| format!("{a}.sqrt()"))),
        Mnemonic::Rcpss => Some(lower_ss_unary(insn, |a| format!("1.0_f32 / {a}"))),
        Mnemonic::Rsqrtss => Some(lower_ss_unary(insn, |a| format!("1.0_f32 / {a}.sqrt()"))),
        Mnemonic::Sqrtss => Some(lower_ss_unary(insn, |a| format!("{a}.sqrt()"))),

        // --- SSE1 shuffle / bitwise ---
        Mnemonic::Shufps => Some(lower_shufps(insn)),
        Mnemonic::Unpcklps => Some(lower_unpcklps(insn)),
        Mnemonic::Unpckhps => Some(lower_unpckhps(insn)),
        Mnemonic::Xorps => Some(lower_ps_bitop(insn, "^")),
        Mnemonic::Andps => Some(lower_ps_bitop(insn, "&")),
        Mnemonic::Orps => Some(lower_ps_bitop(insn, "|")),
        Mnemonic::Andnps => Some(lower_ps_andn(insn)),

        // --- SSE1 compare / convert ---
        Mnemonic::Ucomiss | Mnemonic::Comiss => Some(lower_ucomiss(insn)),
        Mnemonic::Cvtsi2ss => Some(lower_cvtsi2ss(insn)),
        Mnemonic::Cvttss2si | Mnemonic::Cvtss2si => Some(lower_cvttss2si(insn)),

        _ => None,
    }
}

fn st_index(reg: Register) -> usize {
    match reg {
        Register::ST0 => 0,
        Register::ST1 => 1,
        Register::ST2 => 2,
        Register::ST3 => 3,
        Register::ST4 => 4,
        Register::ST5 => 5,
        Register::ST6 => 6,
        Register::ST7 => 7,
        _ => 0,
    }
}

fn xmm_index(reg: Register) -> usize {
    match reg {
        Register::XMM0 => 0,
        Register::XMM1 => 1,
        Register::XMM2 => 2,
        Register::XMM3 => 3,
        Register::XMM4 => 4,
        Register::XMM5 => 5,
        Register::XMM6 => 6,
        Register::XMM7 => 7,
        _ => 0,
    }
}

fn read_x87_mem_f64(insn: &Instruction) -> String {
    let addr = effective_addr_expr(insn);
    let fs = is_fs_override(insn);
    match insn.memory_size() {
        MemorySize::Float32 => {
            let bits = read_mem_expr(&addr, 32, fs);
            format!("(f32::from_bits({bits}) as f64)")
        }
        MemorySize::Float64 => {
            let bits = read_mem_expr(&addr, 64, fs);
            format!("f64::from_bits({bits})")
        }
        _ => {
            // Best-effort fallback for 80-bit or untyped memory operands: read low 64 bits.
            let bits = read_mem_expr(&addr, 64, fs);
            format!("f64::from_bits({bits})")
        }
    }
}

fn write_x87_mem_f64(insn: &Instruction, val_expr: &str) -> String {
    let addr = effective_addr_expr(insn);
    let fs = is_fs_override(insn);
    match insn.memory_size() {
        MemorySize::Float32 => write_mem_stmt(&addr, 32, fs, &format!("(({val_expr}) as f32).to_bits()")),
        MemorySize::Float64 => write_mem_stmt(&addr, 64, fs, &format!("({val_expr}).to_bits()")),
        _ => write_mem_stmt(&addr, 64, fs, &format!("({val_expr}).to_bits()")),
    }
}

fn read_x87_src_f64(insn: &Instruction, op: u32) -> String {
    if insn.op_kind(op) == OpKind::Register {
        format!("ctx.fpu.st({})", st_index(insn.op_register(op)))
    } else {
        read_x87_mem_f64(insn)
    }
}

fn lower_fld(insn: &Instruction) -> String {
    let val = read_x87_src_f64(insn, 0);
    format!("{{ let _v = {val}; ctx.fpu.push(_v); }}")
}

fn lower_fild(insn: &Instruction) -> String {
    let addr = effective_addr_expr(insn);
    let fs = is_fs_override(insn);
    let val = match insn.memory_size() {
        MemorySize::Int16 => {
            let raw = read_mem_expr(&addr, 16, fs);
            format!("(({raw}) as i16 as f64)")
        }
        MemorySize::Int64 => {
            let raw = read_mem_expr(&addr, 64, fs);
            format!("(({raw}) as i64 as f64)")
        }
        _ => {
            let raw = read_mem_expr(&addr, 32, fs);
            format!("(({raw}) as i32 as f64)")
        }
    };
    format!("{{ let _v = {val}; ctx.fpu.push(_v); }}")
}

fn lower_fst(insn: &Instruction, pop: bool) -> String {
    if insn.op0_kind() == OpKind::Register {
        let idx = st_index(insn.op0_register());
        if pop {
            format!("{{ let _v = ctx.fpu.st(0); ctx.fpu.set_st({idx}, _v); ctx.fpu.pop(); }}")
        } else {
            format!("{{ let _v = ctx.fpu.st(0); ctx.fpu.set_st({idx}, _v); }}")
        }
    } else {
        let store = write_x87_mem_f64(insn, "_v");
        if pop {
            format!("{{ let _v = ctx.fpu.pop(); {store} }}")
        } else {
            format!("{{ let _v = ctx.fpu.st(0); {store} }}")
        }
    }
}

fn lower_fist(insn: &Instruction, pop: bool) -> String {
    let addr = effective_addr_expr(insn);
    let fs = is_fs_override(insn);
    let store = match insn.memory_size() {
        MemorySize::Int16 => write_mem_stmt(&addr, 16, fs, "(_v.round() as i16 as u16)"),
        MemorySize::Int64 => write_mem_stmt(&addr, 64, fs, "(_v.round() as i64 as u64)"),
        _ => write_mem_stmt(&addr, 32, fs, "(_v.round() as i32 as u32)"),
    };
    if pop {
        format!("{{ let _v = ctx.fpu.pop(); {store} }}")
    } else {
        format!("{{ let _v = ctx.fpu.st(0); {store} }}")
    }
}

fn read_x87_int_mem_f64(insn: &Instruction) -> String {
    let addr = effective_addr_expr(insn);
    let fs = is_fs_override(insn);
    match insn.memory_size() {
        MemorySize::Int16 => {
            let raw = read_mem_expr(&addr, 16, fs);
            format!("(({raw}) as i16 as f64)")
        }
        MemorySize::Int64 => {
            let raw = read_mem_expr(&addr, 64, fs);
            format!("(({raw}) as i64 as f64)")
        }
        _ => {
            let raw = read_mem_expr(&addr, 32, fs);
            format!("(({raw}) as i32 as f64)")
        }
    }
}

fn lower_fpu_int_binop(insn: &Instruction, op: &str, reverse: bool) -> String {
    let src = read_x87_int_mem_f64(insn);
    let expr = if reverse {
        format!("_b {op} _a")
    } else {
        format!("_a {op} _b")
    };
    format!("{{ let _a = ctx.fpu.st(0); let _b = {src}; ctx.fpu.set_st(0, {expr}); }}")
}

fn lower_ficom(insn: &Instruction, pops: usize) -> String {
    let rhs = read_x87_int_mem_f64(insn);
    let mut s = format!("{{ let _a = ctx.fpu.st(0); let _b = {rhs}; ctx.fpu.compare(_a, _b);");
    for _ in 0..pops {
        s.push_str(" ctx.fpu.pop();");
    }
    s.push_str(" }");
    s
}

fn lower_fcomi(insn: &Instruction, pop: bool) -> String {
    let rhs = if insn.op_count() >= 2 && insn.op1_kind() == OpKind::Register {
        format!("ctx.fpu.st({})", st_index(insn.op1_register()))
    } else if insn.op_count() >= 1 && insn.op0_kind() == OpKind::Register {
        format!("ctx.fpu.st({})", st_index(insn.op0_register()))
    } else {
        "ctx.fpu.st(1)".to_string()
    };
    let pop_stmt = if pop { " ctx.fpu.pop();" } else { "" };
    format!(
        "{{ let _a = ctx.fpu.st(0); let _b = {rhs}; match _a.partial_cmp(&_b) {{ Some(core::cmp::Ordering::Greater) => {{ ctx.zf = false; ctx.pf = false; ctx.cf = false; }}, Some(core::cmp::Ordering::Less) => {{ ctx.zf = false; ctx.pf = false; ctx.cf = true; }}, Some(core::cmp::Ordering::Equal) => {{ ctx.zf = true; ctx.pf = false; ctx.cf = false; }}, None => {{ ctx.zf = true; ctx.pf = true; ctx.cf = true; }}, }} ctx.of = false; ctx.af = false; ctx.sf = false;{pop_stmt} }}"
    )
}

fn lower_fpu_binop(insn: &Instruction, op: &str, pop: bool, reverse: bool) -> String {
    if insn.op_count() == 0 {
        let expr = if reverse {
            format!("_b {op} _a")
        } else {
            format!("_a {op} _b")
        };
        if pop {
            return format!(
                "{{ let _a = ctx.fpu.st(1); let _b = ctx.fpu.st(0); ctx.fpu.set_st(1, {expr}); ctx.fpu.pop(); }}"
            );
        }
        return format!(
            "{{ let _a = ctx.fpu.st(0); let _b = ctx.fpu.st(1); ctx.fpu.set_st(0, {expr}); }}"
        );
    }

    if insn.op_count() == 1 {
        let src = read_x87_src_f64(insn, 0);
        let expr = if reverse {
            format!("_b {op} _a")
        } else {
            format!("_a {op} _b")
        };
        return format!(
            "{{ let _a = ctx.fpu.st(0); let _b = {src}; ctx.fpu.set_st(0, {expr}); }}"
        );
    }

    // Two register operands: fop st(dst), st(src)
    let dst_idx = st_index(insn.op0_register());
    let src_idx = st_index(insn.op1_register());
    let expr = if reverse {
        format!("_b {op} _a")
    } else {
        format!("_a {op} _b")
    };
    if pop {
        format!(
            "{{ let _a = ctx.fpu.st({dst_idx}); let _b = ctx.fpu.st({src_idx}); ctx.fpu.set_st({dst_idx}, {expr}); ctx.fpu.pop(); }}"
        )
    } else {
        format!(
            "{{ let _a = ctx.fpu.st({dst_idx}); let _b = ctx.fpu.st({src_idx}); ctx.fpu.set_st({dst_idx}, {expr}); }}"
        )
    }
}

fn lower_fcom(insn: &Instruction, pops: usize) -> String {
    let rhs = if insn.op_count() >= 1 {
        read_x87_src_f64(insn, 0)
    } else {
        "ctx.fpu.st(1)".to_string()
    };
    let mut s = format!("{{ let _a = ctx.fpu.st(0); let _b = {rhs}; ctx.fpu.compare(_a, _b);");
    for _ in 0..pops {
        s.push_str(" ctx.fpu.pop();");
    }
    s.push_str(" }");
    s
}

fn lower_fnstsw(insn: &Instruction) -> String {
    if insn.op0_kind() == OpKind::Register {
        "ctx.set_ax(ctx.fpu.status_word);".to_string()
    } else {
        let addr = effective_addr_expr(insn);
        let fs = is_fs_override(insn);
        write_mem_stmt(&addr, 16, fs, "ctx.fpu.status_word")
    }
}

fn read_xmm_or_mem_expr(insn: &Instruction, op: u32) -> String {
    if insn.op_kind(op) == OpKind::Register {
        format!("ctx.xmm[{}]", xmm_index(insn.op_register(op)))
    } else {
        let addr = effective_addr_expr(insn);
        let fs = is_fs_override(insn);
        let raw = read_mem_expr(&addr, 128, fs);
        format!(
            "{{ let _v = {raw}; [_v as u32, (_v >> 32) as u32, (_v >> 64) as u32, (_v >> 96) as u32] }}"
        )
    }
}

fn read_ss_or_mem_expr(insn: &Instruction, op: u32) -> String {
    if insn.op_kind(op) == OpKind::Register {
        format!("ctx.xmm[{}][0]", xmm_index(insn.op_register(op)))
    } else {
        let addr = effective_addr_expr(insn);
        let fs = is_fs_override(insn);
        read_mem_expr(&addr, 32, fs)
    }
}

fn lower_movps(insn: &Instruction) -> String {
    if insn.op0_kind() == OpKind::Register {
        let dst = xmm_index(insn.op0_register());
        let src = read_xmm_or_mem_expr(insn, 1);
        format!("ctx.xmm[{dst}] = {src};")
    } else {
        let src = xmm_index(insn.op1_register());
        let addr = effective_addr_expr(insn);
        let fs = is_fs_override(insn);
        let st = write_mem_stmt(
            &addr,
            128,
            fs,
            &format!(
                "((ctx.xmm[{src}][0] as u128) | ((ctx.xmm[{src}][1] as u128) << 32) | ((ctx.xmm[{src}][2] as u128) << 64) | ((ctx.xmm[{src}][3] as u128) << 96))"
            ),
        );
        st
    }
}

fn lower_movss(insn: &Instruction) -> String {
    if insn.op0_kind() == OpKind::Register {
        let dst = xmm_index(insn.op0_register());
        if insn.op1_kind() == OpKind::Register {
            let src = xmm_index(insn.op1_register());
            format!("ctx.xmm[{dst}][0] = ctx.xmm[{src}][0];")
        } else {
            let addr = effective_addr_expr(insn);
            let fs = is_fs_override(insn);
            let raw = read_mem_expr(&addr, 32, fs);
            format!("ctx.xmm[{dst}] = [{raw}, 0, 0, 0];")
        }
    } else {
        let src = xmm_index(insn.op1_register());
        let addr = effective_addr_expr(insn);
        let fs = is_fs_override(insn);
        write_mem_stmt(&addr, 32, fs, &format!("ctx.xmm[{src}][0]"))
    }
}

fn lower_movlps(insn: &Instruction) -> String {
    let addr = effective_addr_expr(insn);
    let fs = is_fs_override(insn);
    if insn.op0_kind() == OpKind::Register {
        let dst = xmm_index(insn.op0_register());
        let raw = read_mem_expr(&addr, 64, fs);
        format!("{{ let _v = {raw}; ctx.xmm[{dst}][0] = _v as u32; ctx.xmm[{dst}][1] = (_v >> 32) as u32; }}")
    } else {
        let src = xmm_index(insn.op1_register());
        write_mem_stmt(
            &addr,
            64,
            fs,
            &format!("((ctx.xmm[{src}][0] as u64) | ((ctx.xmm[{src}][1] as u64) << 32))"),
        )
    }
}

fn lower_fcmov(insn: &Instruction, cond: &str) -> String {
    let src = if insn.op_count() >= 2 && insn.op1_kind() == OpKind::Register {
        st_index(insn.op1_register())
    } else {
        0
    };
    format!("if {cond} {{ let _v = ctx.fpu.st({src}); ctx.fpu.set_st(0, _v); }}")
}

fn lower_movlhps(insn: &Instruction) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = xmm_index(insn.op1_register());
    format!(
        "{{ let _b = ctx.xmm[{src}]; ctx.xmm[{dst}][2] = _b[0]; ctx.xmm[{dst}][3] = _b[1]; }}"
    )
}

fn lower_movhlps(insn: &Instruction) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = xmm_index(insn.op1_register());
    format!(
        "{{ let _b = ctx.xmm[{src}]; ctx.xmm[{dst}][0] = _b[2]; ctx.xmm[{dst}][1] = _b[3]; }}"
    )
}

fn lower_movhps(insn: &Instruction) -> String {
    let addr = effective_addr_expr(insn);
    let fs = is_fs_override(insn);
    if insn.op0_kind() == OpKind::Register {
        let dst = xmm_index(insn.op0_register());
        let raw = read_mem_expr(&addr, 64, fs);
        format!("{{ let _v = {raw}; ctx.xmm[{dst}][2] = _v as u32; ctx.xmm[{dst}][3] = (_v >> 32) as u32; }}")
    } else {
        let src = xmm_index(insn.op1_register());
        write_mem_stmt(
            &addr,
            64,
            fs,
            &format!("((ctx.xmm[{src}][2] as u64) | ((ctx.xmm[{src}][3] as u64) << 32))"),
        )
    }
}

fn lower_ps_binop<F: Fn(&str, &str) -> String>(insn: &Instruction, f: F) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = read_xmm_or_mem_expr(insn, 1);
    let lane = f("f32::from_bits(_a[_i])", "f32::from_bits(_b[_i])");
    format!(
        "{{ let _a = ctx.xmm[{dst}]; let _b = {src}; for _i in 0..4 {{ ctx.xmm[{dst}][_i] = ({lane}).to_bits(); }} }}"
    )
}

fn lower_ps_unary<F: Fn(&str) -> String>(insn: &Instruction, f: F) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = read_xmm_or_mem_expr(insn, 1);
    let lane = f("f32::from_bits(_b[_i])");
    format!(
        "{{ let _b = {src}; for _i in 0..4 {{ ctx.xmm[{dst}][_i] = ({lane}).to_bits(); }} }}"
    )
}

fn lower_ss_binop<F: Fn(&str, &str) -> String>(insn: &Instruction, f: F) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = read_ss_or_mem_expr(insn, 1);
    let expr = f("f32::from_bits(_a)", "f32::from_bits(_b)");
    format!(
        "{{ let _a = ctx.xmm[{dst}][0]; let _b = {src}; ctx.xmm[{dst}][0] = ({expr}).to_bits(); }}"
    )
}

fn lower_ss_unary<F: Fn(&str) -> String>(insn: &Instruction, f: F) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = read_ss_or_mem_expr(insn, 1);
    let expr = f("f32::from_bits(_b)");
    format!("{{ let _b = {src}; ctx.xmm[{dst}][0] = ({expr}).to_bits(); }}")
}

fn lower_unpcklps(insn: &Instruction) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = read_xmm_or_mem_expr(insn, 1);
    format!(
        "{{ let _a = ctx.xmm[{dst}]; let _b = {src}; ctx.xmm[{dst}] = [_a[0], _b[0], _a[1], _b[1]]; }}"
    )
}

fn lower_unpckhps(insn: &Instruction) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = read_xmm_or_mem_expr(insn, 1);
    format!(
        "{{ let _a = ctx.xmm[{dst}]; let _b = {src}; ctx.xmm[{dst}] = [_a[2], _b[2], _a[3], _b[3]]; }}"
    )
}

fn lower_ps_andn(insn: &Instruction) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = read_xmm_or_mem_expr(insn, 1);
    format!(
        "{{ let _a = ctx.xmm[{dst}]; let _b = {src}; for _i in 0..4 {{ ctx.xmm[{dst}][_i] = (!_a[_i]) & _b[_i]; }} }}"
    )
}

fn lower_shufps(insn: &Instruction) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = read_xmm_or_mem_expr(insn, 1);
    let imm = insn.immediate8();
    let l0 = imm & 3;
    let l1 = (imm >> 2) & 3;
    let l2 = (imm >> 4) & 3;
    let l3 = (imm >> 6) & 3;
    format!(
        "{{ let _a = ctx.xmm[{dst}]; let _b = {src}; ctx.xmm[{dst}] = [_a[{l0}], _a[{l1}], _b[{l2}], _b[{l3}]]; }}"
    )
}

fn lower_ps_bitop(insn: &Instruction, op: &str) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = read_xmm_or_mem_expr(insn, 1);
    format!(
        "{{ let _a = ctx.xmm[{dst}]; let _b = {src}; for _i in 0..4 {{ ctx.xmm[{dst}][_i] = _a[_i] {op} _b[_i]; }} }}"
    )
}

fn lower_ucomiss(insn: &Instruction) -> String {
    let a = format!("f32::from_bits(ctx.xmm[{}][0])", xmm_index(insn.op0_register()));
    let b = format!("f32::from_bits({})", read_ss_or_mem_expr(insn, 1));
    format!(
        "{{ let _a = {a}; let _b = {b}; match _a.partial_cmp(&_b) {{ Some(core::cmp::Ordering::Greater) => {{ ctx.zf = false; ctx.pf = false; ctx.cf = false; }}, Some(core::cmp::Ordering::Less) => {{ ctx.zf = false; ctx.pf = false; ctx.cf = true; }}, Some(core::cmp::Ordering::Equal) => {{ ctx.zf = true; ctx.pf = false; ctx.cf = false; }}, None => {{ ctx.zf = true; ctx.pf = true; ctx.cf = true; }}, }} ctx.of = false; ctx.af = false; ctx.sf = false; }}"
    )
}

fn lower_cvtsi2ss(insn: &Instruction) -> String {
    let dst = xmm_index(insn.op0_register());
    let src = if insn.op1_kind() == OpKind::Register {
        crate::lifter::read_reg_expr(insn.op1_register())
    } else {
        let addr = effective_addr_expr(insn);
        let fs = is_fs_override(insn);
        read_mem_expr(&addr, 32, fs)
    };
    format!("ctx.xmm[{dst}][0] = (({src}) as i32 as f32).to_bits();")
}

fn lower_cvttss2si(insn: &Instruction) -> String {
    let src = read_ss_or_mem_expr(insn, 1);
    let val = format!("(f32::from_bits({src}) as i32 as u32)");
    crate::lifter::write_reg_stmt(insn.op0_register(), &val)
}
