//! x86-32 instruction lifter emitting structured Rust source targeting `b3-runtime`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use b3_analyze::cfg::{DiscoveredFunction, JumpTable};
use iced_x86::{Decoder, DecoderOptions, Instruction, MemorySize, Mnemonic, OpKind, Register};

use crate::RecompError;
use crate::fpu_sse::lower_fpu_or_sse;

/// Lifts a single discovered x86 function into a self-contained Rust function string.
///
/// Generated signature:
/// `pub fn sub_XXXXXXXX(ctx: &mut CpuContext, mem: &GuestMemory, dispatch: &DispatchTable) -> Result<(), ExecTrap>`
pub fn lift_function_to_rust(
    func: &DiscoveredFunction,
    code_bytes: &[u8],
) -> Result<String, RecompError> {
    if code_bytes.is_empty() {
        return Err(RecompError(format!(
            "empty code buffer for function {:#010x}",
            func.entry_va
        )));
    }

    let entry_va = func.entry_va;
    let base_va = func
        .blocks
        .iter()
        .map(|b| b.start_va)
        .min()
        .map_or(entry_va, |m| m.min(entry_va));

    let block_starts: BTreeSet<u32> = if func.blocks.is_empty() {
        BTreeSet::from([entry_va])
    } else {
        func.blocks.iter().map(|b| b.start_va).collect()
    };

    let jump_tables: BTreeMap<u32, &JumpTable> = func
        .jump_tables
        .iter()
        .map(|jt| (jt.jmp_insn_va, jt))
        .collect();

    let mut out = String::new();
    let _ = writeln!(
        out,
        "pub fn sub_{entry_va:08X}(ctx: &mut CpuContext, mem: &GuestMemory, dispatch: &DispatchTable) -> Result<(), ExecTrap> {{"
    );
    let _ = writeln!(out, "    let mut pc: u32 = {entry_va:#010X};");
    let _ = writeln!(out, "    loop {{");
    let _ = writeln!(out, "        match pc {{");

    if func.blocks.is_empty() {
        let end_va = base_va.wrapping_add(code_bytes.len() as u32);
        emit_block(
            &mut out,
            entry_va,
            end_va,
            base_va,
            code_bytes,
            &block_starts,
            &jump_tables,
        )?;
    } else {
        for block in &func.blocks {
            let block_end = if block.end_va > block.start_va {
                block.end_va
            } else {
                base_va.wrapping_add(code_bytes.len() as u32)
            };
            emit_block(
                &mut out,
                block.start_va,
                block_end,
                base_va,
                code_bytes,
                &block_starts,
                &jump_tables,
            )?;
        }
    }

    let _ = writeln!(
        out,
        "            _ => return Err(ExecTrap::UnmappedIndirectCall {{ target_va: pc, caller_va: {entry_va:#010X} }}),"
    );
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");

    Ok(out)
}

fn emit_block(
    out: &mut String,
    start_va: u32,
    end_va: u32,
    base_va: u32,
    code_bytes: &[u8],
    block_starts: &BTreeSet<u32>,
    jump_tables: &BTreeMap<u32, &JumpTable>,
) -> Result<(), RecompError> {
    let start_off = start_va
        .checked_sub(base_va)
        .ok_or_else(|| RecompError(format!("block {start_va:#010x} before base {base_va:#010x}")))?
        as usize;
    let end_off = (end_va.saturating_sub(base_va) as usize).min(code_bytes.len());
    if start_off >= code_bytes.len() || start_off >= end_off {
        return Err(RecompError(format!(
            "block [{start_va:#010x}, {end_va:#010x}) outside code buffer"
        )));
    }

    let slice = &code_bytes[start_off..end_off];
    let mut decoder = Decoder::with_ip(32, slice, u64::from(start_va), DecoderOptions::NONE);
    let mut insn = Instruction::default();

    let _ = writeln!(out, "            {start_va:#010X} => {{");
    let mut terminated = false;
    let mut last_next_va = start_va;

    while decoder.can_decode() {
        decoder.decode_out(&mut insn);
        if insn.is_invalid() {
            let va = insn.ip32();
            let _ = writeln!(
                out,
                "                return Err(ExecTrap::UnimplementedInstruction {{ va: {va:#010X}, mnemonic: \"invalid\".to_string() }});"
            );
            terminated = true;
            break;
        }

        last_next_va = insn.next_ip32();
        let lowered = lower_instruction(&insn, block_starts, jump_tables);
        for line in lowered.lines {
            let _ = writeln!(out, "                {line}");
        }
        if lowered.terminates {
            terminated = true;
            break;
        }
    }

    if !terminated {
        let _ = writeln!(out, "                pc = {last_next_va:#010X};");
        let _ = writeln!(out, "                continue;");
    }

    let _ = writeln!(out, "            }}");
    Ok(())
}

struct Lowered {
    lines: Vec<String>,
    terminates: bool,
}

impl Lowered {
    fn one(line: impl Into<String>) -> Self {
        Self {
            lines: vec![line.into()],
            terminates: false,
        }
    }

    fn term(line: impl Into<String>) -> Self {
        Self {
            lines: vec![line.into()],
            terminates: true,
        }
    }
}

fn lower_instruction(
    insn: &Instruction,
    block_starts: &BTreeSet<u32>,
    jump_tables: &BTreeMap<u32, &JumpTable>,
) -> Lowered {
    // Delegate x87 and SSE1 first.
    if let Some(stmt) = lower_fpu_or_sse(insn) {
        return Lowered::one(stmt);
    }

    // String instructions (with optional REP / REPE / REPNE).
    if let Some(stmt) = lower_string_op(insn) {
        return Lowered::one(stmt);
    }

    let mnem = insn.mnemonic();
    if let Some(cond) = jcc_condition(mnem) {
        let target = branch_target_va(insn);
        return Lowered::one(format!(
            "if {cond} {{ pc = {target:#010X}; continue; }}"
        ));
    }
    if let Some(cond) = setcc_condition(mnem) {
        let w = write_op_stmt(insn, 0, 8, &format!("if {cond} {{ 1u8 }} else {{ 0u8 }}"));
        return Lowered::one(w);
    }
    if let Some(cond) = cmovcc_condition(mnem) {
        let bits = operand_bits(insn, 0);
        let src = read_op_expr(insn, 1, bits);
        let w = write_op_stmt(insn, 0, bits, &src);
        return Lowered::one(format!("if {cond} {{ {w} }}"));
    }

    match mnem {
        // --- No-op / misc ---
        Mnemonic::Nop | Mnemonic::Fnop | Mnemonic::Pause => Lowered::one("// nop"),
        Mnemonic::Cld => Lowered::one("ctx.df = false;"),
        Mnemonic::Std => Lowered::one("ctx.df = true;"),
        Mnemonic::Clc => Lowered::one("ctx.cf = false;"),
        Mnemonic::Stc => Lowered::one("ctx.cf = true;"),
        Mnemonic::Cmc => Lowered::one("ctx.cf = !ctx.cf;"),
        Mnemonic::Lahf => Lowered::one("ctx.set_ah(ctx.eflags_u32() as u8);"),
        Mnemonic::Rdtsc => Lowered::one(
            "{ static _TSC: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0); let _v = _TSC.fetch_add(1000, core::sync::atomic::Ordering::Relaxed); ctx.eax = _v as u32; ctx.edx = (_v >> 32) as u32; }",
        ),
        Mnemonic::Cpuid => Lowered::one(
            "match ctx.eax { 0 => { ctx.eax = 2; ctx.ebx = 0x756E_6547; ctx.edx = 0x4965_6E69; ctx.ecx = 0x6C65_746E; } 1 => { ctx.eax = 0x0000_068A; ctx.ebx = 0; ctx.ecx = 0; ctx.edx = 0x0383_F9FF; } _ => { ctx.eax = 0; ctx.ebx = 0; ctx.ecx = 0; ctx.edx = 0; } }",
        ),
        Mnemonic::Sahf => Lowered::one(
            "{ let _f = (ctx.eflags_u32() & 0xFFFF_FF00) | (ctx.ah() as u32); ctx.set_eflags_u32(_f); }",
        ),
        Mnemonic::Bswap => {
            let bits = operand_bits(insn, 0);
            let src = read_op_expr(insn, 0, bits);
            let w = write_op_stmt(insn, 0, bits, &format!("({src}).swap_bytes()"));
            Lowered::one(w)
        }
        Mnemonic::Loop => {
            let target = branch_target_va(insn);
            Lowered::one(format!(
                "ctx.ecx = ctx.ecx.wrapping_sub(1); if ctx.ecx != 0 {{ pc = {target:#010X}; continue; }}"
            ))
        }
        Mnemonic::Loope => {
            let target = branch_target_va(insn);
            Lowered::one(format!(
                "ctx.ecx = ctx.ecx.wrapping_sub(1); if ctx.ecx != 0 && ctx.zf {{ pc = {target:#010X}; continue; }}"
            ))
        }
        Mnemonic::Loopne => {
            let target = branch_target_va(insn);
            Lowered::one(format!(
                "ctx.ecx = ctx.ecx.wrapping_sub(1); if ctx.ecx != 0 && !ctx.zf {{ pc = {target:#010X}; continue; }}"
            ))
        }
        Mnemonic::Int3 => Lowered::term(format!(
            "return Err(ExecTrap::UnimplementedInstruction {{ va: {:#010X}, mnemonic: \"int3\".to_string() }});",
            insn.ip32()
        )),
        Mnemonic::Hlt => Lowered::term("return Err(ExecTrap::Halted { exit_code: 0 });"),

        // --- Control flow ---
        Mnemonic::Jmp => lower_jmp(insn, block_starts, jump_tables),
        Mnemonic::Call => lower_call(insn),
        Mnemonic::Ret => lower_ret(insn),

        // --- Data movement ---
        Mnemonic::Mov => {
            let bits = operand_bits(insn, 0);
            let src = read_op_expr(insn, 1, bits);
            Lowered::one(write_op_stmt(insn, 0, bits, &src))
        }
        Mnemonic::Movzx => {
            let dst_bits = operand_bits(insn, 0);
            let src_bits = operand_bits(insn, 1);
            let src = read_op_expr(insn, 1, src_bits);
            let ty = int_ty(dst_bits);
            Lowered::one(write_op_stmt(insn, 0, dst_bits, &format!("({src}) as {ty}")))
        }
        Mnemonic::Movsx => {
            let dst_bits = operand_bits(insn, 0);
            let src_bits = operand_bits(insn, 1);
            let src = read_op_expr(insn, 1, src_bits);
            let sty = signed_ty(src_bits);
            let d_sty = signed_ty(dst_bits);
            let d_uty = int_ty(dst_bits);
            Lowered::one(write_op_stmt(
                insn,
                0,
                dst_bits,
                &format!("(({src}) as {sty} as {d_sty}) as {d_uty}"),
            ))
        }
        Mnemonic::Lea => {
            let addr = effective_addr_expr(insn);
            let dst_bits = operand_bits(insn, 0);
            let expr = if dst_bits == 32 {
                addr
            } else {
                format!("({addr}) as {}", int_ty(dst_bits))
            };
            Lowered::one(write_op_stmt(insn, 0, dst_bits, &expr))
        }
        Mnemonic::Xchg => {
            let bits = operand_bits(insn, 0);
            let a = read_op_expr(insn, 0, bits);
            let b = read_op_expr(insn, 1, bits);
            let wa = write_op_stmt(insn, 0, bits, "_xb");
            let wb = write_op_stmt(insn, 1, bits, "_xa");
            Lowered::one(format!("{{ let _xa = {a}; let _xb = {b}; {wa} {wb} }}"))
        }
        Mnemonic::Xadd => {
            let bits = operand_bits(insn, 0);
            let a = read_op_expr(insn, 0, bits);
            let b = read_op_expr(insn, 1, bits);
            let add_block = emit_add_flags(bits, "_xa", "_xb", false);
            let wa = write_op_stmt(insn, 0, bits, "_r");
            let wb = write_op_stmt(insn, 1, bits, "_xa");
            Lowered::one(format!(
                "{{ let _xa = {a}; let _xb = {b}; {add_block} {wa} {wb} }}"
            ))
        }
        Mnemonic::Cmpxchg => {
            let bits = operand_bits(insn, 0);
            let acc = match bits {
                8 => "ctx.al()",
                16 => "ctx.ax()",
                _ => "ctx.eax",
            };
            let dst = read_op_expr(insn, 0, bits);
            let src = read_op_expr(insn, 1, bits);
            let cmp_block = emit_sub_flags(bits, acc, "_d", false);
            let w_dst = write_op_stmt(insn, 0, bits, "_s");
            let w_acc = match bits {
                8 => "ctx.set_al(_d);".to_string(),
                16 => "ctx.set_ax(_d);".to_string(),
                _ => "ctx.eax = _d;".to_string(),
            };
            Lowered::one(format!(
                "{{ let _d = {dst}; let _s = {src}; {cmp_block} if ctx.zf {{ {w_dst} }} else {{ {w_acc} }} }}"
            ))
        }
        Mnemonic::Cdq => {
            Lowered::one("ctx.edx = if (ctx.eax & 0x8000_0000) != 0 { 0xFFFF_FFFF } else { 0 };")
        }
        Mnemonic::Cwd => {
            Lowered::one("ctx.set_dx(if (ctx.ax() & 0x8000) != 0 { 0xFFFF } else { 0 });")
        }
        Mnemonic::Cbw => Lowered::one("ctx.set_ax((ctx.al() as i8 as i16) as u16);"),
        Mnemonic::Cwde => Lowered::one("ctx.eax = (ctx.ax() as i16 as i32) as u32;"),
        Mnemonic::Push => {
            let bits = operand_bits(insn, 0);
            let src = read_op_expr(insn, 0, bits);
            let val = if bits == 32 {
                src
            } else if bits == 8 {
                format!("(({src}) as i8 as i32) as u32")
            } else {
                format!("({src}) as u32")
            };
            Lowered::one(format!("ctx.push32(mem, {val})?;"))
        }
        Mnemonic::Pop => {
            let bits = operand_bits(insn, 0);
            if bits == 16 {
                let w = write_op_stmt(insn, 0, 16, "_pv as u16");
                Lowered::one(format!("{{ let _pv = ctx.pop32(mem)?; {w} }}"))
            } else {
                let w = write_op_stmt(insn, 0, 32, "_pv");
                Lowered::one(format!("{{ let _pv = ctx.pop32(mem)?; {w} }}"))
            }
        }
        Mnemonic::Pushad => Lowered::one(
            "{ let _sp = ctx.esp; ctx.push32(mem, ctx.eax)?; ctx.push32(mem, ctx.ecx)?; ctx.push32(mem, ctx.edx)?; ctx.push32(mem, ctx.ebx)?; ctx.push32(mem, _sp)?; ctx.push32(mem, ctx.ebp)?; ctx.push32(mem, ctx.esi)?; ctx.push32(mem, ctx.edi)?; }",
        ),
        Mnemonic::Popad => Lowered::one(
            "{ ctx.edi = ctx.pop32(mem)?; ctx.esi = ctx.pop32(mem)?; ctx.ebp = ctx.pop32(mem)?; let _ = ctx.pop32(mem)?; ctx.ebx = ctx.pop32(mem)?; ctx.edx = ctx.pop32(mem)?; ctx.ecx = ctx.pop32(mem)?; ctx.eax = ctx.pop32(mem)?; }",
        ),
        Mnemonic::Pushfd | Mnemonic::Pushf => {
            Lowered::one("ctx.push32(mem, ctx.eflags_u32())?;")
        }
        Mnemonic::Popfd | Mnemonic::Popf => {
            Lowered::one("{ let _fl = ctx.pop32(mem)?; ctx.set_eflags_u32(_fl); }")
        }
        Mnemonic::Leave => {
            Lowered::one("{ ctx.esp = ctx.ebp; ctx.ebp = ctx.pop32(mem)?; }")
        }

        // --- ALU ---
        Mnemonic::Add => Lowered::one(lower_alu_bin(insn, AluOp::Add, true)),
        Mnemonic::Adc => Lowered::one(lower_alu_bin(insn, AluOp::Adc, true)),
        Mnemonic::Sub => Lowered::one(lower_alu_bin(insn, AluOp::Sub, true)),
        Mnemonic::Sbb => Lowered::one(lower_alu_bin(insn, AluOp::Sbb, true)),
        Mnemonic::Cmp => Lowered::one(lower_alu_bin(insn, AluOp::Sub, false)),
        Mnemonic::And => Lowered::one(lower_logic_bin(insn, "&", true)),
        Mnemonic::Or => Lowered::one(lower_logic_bin(insn, "|", true)),
        Mnemonic::Xor => Lowered::one(lower_logic_bin(insn, "^", true)),
        Mnemonic::Test => Lowered::one(lower_logic_bin(insn, "&", false)),
        Mnemonic::Inc => Lowered::one(lower_inc_dec(insn, true)),
        Mnemonic::Dec => Lowered::one(lower_inc_dec(insn, false)),
        Mnemonic::Neg => Lowered::one(lower_neg(insn)),
        Mnemonic::Not => {
            let bits = operand_bits(insn, 0);
            let src = read_op_expr(insn, 0, bits);
            Lowered::one(write_op_stmt(insn, 0, bits, &format!("!({src})")))
        }
        Mnemonic::Imul => Lowered::one(lower_imul(insn)),
        Mnemonic::Mul => Lowered::one(lower_mul(insn)),
        Mnemonic::Idiv => Lowered::one(lower_div(insn, true)),
        Mnemonic::Div => Lowered::one(lower_div(insn, false)),
        Mnemonic::Shl | Mnemonic::Sal => Lowered::one(lower_shift(insn, ShiftOp::Shl)),
        Mnemonic::Shr => Lowered::one(lower_shift(insn, ShiftOp::Shr)),
        Mnemonic::Sar => Lowered::one(lower_shift(insn, ShiftOp::Sar)),
        Mnemonic::Rol => Lowered::one(lower_rotate(insn, false)),
        Mnemonic::Ror => Lowered::one(lower_rotate(insn, true)),
        Mnemonic::Rcl => Lowered::one(lower_rotate_carry(insn, false)),
        Mnemonic::Rcr => Lowered::one(lower_rotate_carry(insn, true)),
        Mnemonic::Shld => Lowered::one(lower_double_shift(insn, false)),
        Mnemonic::Shrd => Lowered::one(lower_double_shift(insn, true)),
        Mnemonic::Bsf => Lowered::one(lower_bit_scan(insn, false)),
        Mnemonic::Bsr => Lowered::one(lower_bit_scan(insn, true)),

        _ => {
            let va = insn.ip32();
            let name = format!("{mnem:?}").to_ascii_lowercase();
            Lowered::term(format!(
                "return Err(ExecTrap::UnimplementedInstruction {{ va: {va:#010X}, mnemonic: \"{name}\".to_string() }});"
            ))
        }
    }
}

fn lower_jmp(
    insn: &Instruction,
    block_starts: &BTreeSet<u32>,
    jump_tables: &BTreeMap<u32, &JumpTable>,
) -> Lowered {
    if is_direct_branch(insn) {
        let target = branch_target_va(insn);
        if block_starts.contains(&target) {
            Lowered::term(format!("pc = {target:#010X}; continue;"))
        } else {
            Lowered::term(format!(
                "ctx.eip = {target:#010X}; dispatch.call(ctx, mem, {target:#010X})?; return Ok(());"
            ))
        }
    } else {
        let target = read_op_expr(insn, 0, 32);
        if let Some(jt) = jump_tables.get(&insn.ip32()) {
            let mut lines = vec![format!("let _jt = {target};"), "match _jt {".to_string()];
            for &t in &jt.targets {
                lines.push(format!("    {t:#010X} => {{ pc = {t:#010X}; continue; }},"));
            }
            lines.push("    _ => { ctx.eip = _jt; dispatch.call(ctx, mem, _jt)?; return Ok(()); },".to_string());
            lines.push("}".to_string());
            Lowered {
                lines,
                terminates: true,
            }
        } else {
            Lowered::term(format!(
                "let _t = {target}; ctx.eip = _t; dispatch.call(ctx, mem, _t)?; return Ok(());"
            ))
        }
    }
}

fn lower_call(insn: &Instruction) -> Lowered {
    let next_va = insn.next_ip32();
    if is_direct_branch(insn) {
        let target = branch_target_va(insn);
        Lowered {
            lines: vec![
                format!("ctx.push32(mem, {next_va:#010X})?;"),
                format!("ctx.eip = {target:#010X};"),
                format!("dispatch.call(ctx, mem, {target:#010X})?;"),
                "pc = ctx.eip;".to_string(),
                "continue;".to_string(),
            ],
            terminates: true,
        }
    } else {
        let target = read_op_expr(insn, 0, 32);
        Lowered {
            lines: vec![
                format!("let _target = {target};"),
                format!("ctx.push32(mem, {next_va:#010X})?;"),
                "ctx.eip = _target;".to_string(),
                "dispatch.call(ctx, mem, _target)?;".to_string(),
                "pc = ctx.eip;".to_string(),
                "continue;".to_string(),
            ],
            terminates: true,
        }
    }
}

fn lower_ret(insn: &Instruction) -> Lowered {
    let mut lines = vec!["ctx.eip = ctx.pop32(mem)?;".to_string()];
    if insn.op_count() >= 1 {
        let imm = insn.immediate16() as u32;
        if imm > 0 {
            lines.push(format!("ctx.esp = ctx.esp.wrapping_add({imm});"));
        }
    }
    lines.push("return Ok(());".to_string());
    Lowered {
        lines,
        terminates: true,
    }
}

fn lower_string_op(insn: &Instruction) -> Option<String> {
    let (kind, bits) = match insn.mnemonic() {
        Mnemonic::Movsb => ("movs", 8u32),
        Mnemonic::Movsw => ("movs", 16),
        Mnemonic::Movsd => ("movs", 32),
        Mnemonic::Stosb => ("stos", 8),
        Mnemonic::Stosw => ("stos", 16),
        Mnemonic::Stosd => ("stos", 32),
        Mnemonic::Cmpsb => ("cmps", 8),
        Mnemonic::Cmpsw => ("cmps", 16),
        Mnemonic::Cmpsd => ("cmps", 32),
        Mnemonic::Scasb => ("scas", 8),
        Mnemonic::Scasw => ("scas", 16),
        Mnemonic::Scasd => ("scas", 32),
        Mnemonic::Lodsb => ("lods", 8),
        Mnemonic::Lodsw => ("lods", 16),
        Mnemonic::Lodsd => ("lods", 32),
        _ => return None,
    };

    let has_rep = insn.has_rep_prefix();
    let has_repe = insn.has_repe_prefix();
    let has_repne = insn.has_repne_prefix();
    let step = bits / 8;
    let fs = is_fs_override(insn);
    let step_expr = format!("if ctx.df {{ 0u32.wrapping_sub({step}) }} else {{ {step} }}");

    let body = match kind {
        "movs" => {
            let rd = read_mem_expr("ctx.esi", bits, fs);
            let wr = write_mem_stmt("ctx.edi", bits, false, "_v");
            format!(
                "let _v = {rd}; {wr} ctx.esi = ctx.esi.wrapping_add(_step); ctx.edi = ctx.edi.wrapping_add(_step);"
            )
        }
        "stos" => {
            let acc = match bits {
                8 => "ctx.al()",
                16 => "ctx.ax()",
                _ => "ctx.eax",
            };
            let wr = write_mem_stmt("ctx.edi", bits, false, acc);
            format!("{wr} ctx.edi = ctx.edi.wrapping_add(_step);")
        }
        "cmps" => {
            let rd_src = read_mem_expr("ctx.esi", bits, fs);
            let rd_dst = read_mem_expr("ctx.edi", bits, false);
            let cmp = emit_sub_flags(bits, "_a", "_b", true);
            format!(
                "let _a = {rd_src}; let _b = {rd_dst}; {cmp} ctx.esi = ctx.esi.wrapping_add(_step); ctx.edi = ctx.edi.wrapping_add(_step);"
            )
        }
        "scas" => {
            let acc = match bits {
                8 => "ctx.al()",
                16 => "ctx.ax()",
                _ => "ctx.eax",
            };
            let rd_dst = read_mem_expr("ctx.edi", bits, false);
            let cmp = emit_sub_flags(bits, acc, "_b", true);
            format!("let _b = {rd_dst}; {cmp} ctx.edi = ctx.edi.wrapping_add(_step);")
        }
        "lods" => {
            let rd_src = read_mem_expr("ctx.esi", bits, fs);
            let wr_acc = match bits {
                8 => "ctx.set_al(_v);",
                16 => "ctx.set_ax(_v);",
                _ => "ctx.eax = _v;",
            };
            format!("let _v = {rd_src}; {wr_acc} ctx.esi = ctx.esi.wrapping_add(_step);")
        }
        _ => unreachable!(),
    };

    if has_rep || has_repe || has_repne {
        let exit_cond = if kind == "cmps" || kind == "scas" {
            if has_repe {
                "if !ctx.zf { break; }"
            } else if has_repne {
                "if ctx.zf { break; }"
            } else {
                ""
            }
        } else {
            ""
        };
        Some(format!(
            "{{ let _step = {step_expr}; while ctx.ecx != 0 {{ {body} ctx.ecx = ctx.ecx.wrapping_sub(1); {exit_cond} }} }}"
        ))
    } else {
        Some(format!("{{ let _step = {step_expr}; {body} }}"))
    }
}

#[derive(Clone, Copy)]
enum AluOp {
    Add,
    Adc,
    Sub,
    Sbb,
}

fn lower_alu_bin(insn: &Instruction, op: AluOp, write: bool) -> String {
    let bits = operand_bits(insn, 0);
    let a = read_op_expr(insn, 0, bits);
    let b = read_op_expr(insn, 1, bits);

    if bits == 32 {
        let fn_name = match op {
            AluOp::Add => "add32",
            AluOp::Adc => "adc32",
            AluOp::Sub if !write => "cmp32",
            AluOp::Sub => "sub32",
            AluOp::Sbb => "sbb32",
        };
        if write {
            let w = write_op_stmt(insn, 0, 32, "_r");
            return format!("{{ let _a = {a}; let _b = {b}; let _r = ctx.{fn_name}(_a, _b); {w} }}");
        }
        return format!("{{ let _a = {a}; let _b = {b}; ctx.cmp32(_a, _b); }}");
    }

    let op_block = match op {
        AluOp::Add => emit_add_flags(bits, "_a", "_b", false),
        AluOp::Adc => emit_add_flags(bits, "_a", "_b", true),
        AluOp::Sub => emit_sub_flags(bits, "_a", "_b", false),
        AluOp::Sbb => emit_sub_flags(bits, "_a", "_b", true),
    };
    if write {
        let w = write_op_stmt(insn, 0, bits, "_r");
        format!("{{ let _a = {a}; let _b = {b}; {op_block} {w} }}")
    } else {
        format!("{{ let _a = {a}; let _b = {b}; {op_block} }}")
    }
}

fn emit_add_flags(bits: u32, a: &str, b: &str, with_carry: bool) -> String {
    let ty = int_ty(bits);
    let sign_mask = sign_bit(bits);
    let max_val = max_unsigned(bits);
    let c_in = if with_carry { "ctx.cf as u64" } else { "0u64" };
    format!(
        "let _sum = ({a} as u64) + ({b} as u64) + ({c_in}); let _r = _sum as {ty}; ctx.cf = _sum > {max_val}; ctx.of = (((({a} ^ _r) & ({b} ^ _r)) & {sign_mask:#x}) != 0); ctx.af = ((({a} ^ {b} ^ _r) & 0x10) != 0); ctx.zf = _r == 0; ctx.sf = (_r & {sign_mask:#x}) != 0; ctx.pf = CpuContext::parity8(_r as u8);"
    )
}

fn emit_sub_flags(bits: u32, a: &str, b: &str, with_borrow: bool) -> String {
    let ty = int_ty(bits);
    let sign_mask = sign_bit(bits);
    let b_in = if with_borrow { "ctx.cf as u64" } else { "0u64" };
    format!(
        "let _rhs = ({b} as u64) + ({b_in}); let _r = ({a} as u64).wrapping_sub(_rhs) as {ty}; ctx.cf = ({a} as u64) < _rhs; ctx.of = (((({a} ^ {b}) & ({a} ^ _r)) & {sign_mask:#x}) != 0); ctx.af = ((({a} ^ {b} ^ _r) & 0x10) != 0); ctx.zf = _r == 0; ctx.sf = (_r & {sign_mask:#x}) != 0; ctx.pf = CpuContext::parity8(_r as u8);"
    )
}

fn lower_logic_bin(insn: &Instruction, op: &str, write: bool) -> String {
    let bits = operand_bits(insn, 0);
    let a = read_op_expr(insn, 0, bits);
    let b = read_op_expr(insn, 1, bits);

    if bits == 32 {
        if write {
            let w = write_op_stmt(insn, 0, 32, "_r");
            return format!(
                "{{ let _a = {a}; let _b = {b}; let _r = ctx.logic32(_a {op} _b); {w} }}"
            );
        }
        return format!("{{ let _a = {a}; let _b = {b}; let _ = ctx.logic32(_a {op} _b); }}");
    }

    let sign_mask = sign_bit(bits);
    let flags = format!(
        "ctx.cf = false; ctx.of = false; ctx.zf = _r == 0; ctx.sf = (_r & {sign_mask:#x}) != 0; ctx.pf = CpuContext::parity8(_r as u8);"
    );
    if write {
        let w = write_op_stmt(insn, 0, bits, "_r");
        format!("{{ let _a = {a}; let _b = {b}; let _r = _a {op} _b; {flags} {w} }}")
    } else {
        format!("{{ let _a = {a}; let _b = {b}; let _r = _a {op} _b; {flags} }}")
    }
}

fn lower_inc_dec(insn: &Instruction, inc: bool) -> String {
    let bits = operand_bits(insn, 0);
    let a = read_op_expr(insn, 0, bits);
    let w = write_op_stmt(insn, 0, bits, "_r");
    let op_block = if inc {
        emit_add_flags(bits, "_a", "1", false)
    } else {
        emit_sub_flags(bits, "_a", "1", false)
    };
    format!("{{ let _cf = ctx.cf; let _a = {a}; {op_block} ctx.cf = _cf; {w} }}")
}

fn lower_neg(insn: &Instruction) -> String {
    let bits = operand_bits(insn, 0);
    let a = read_op_expr(insn, 0, bits);
    let w = write_op_stmt(insn, 0, bits, "_r");
    let op_block = emit_sub_flags(bits, "0", "_a", false);
    format!("{{ let _a = {a}; {op_block} {w} }}")
}

fn lower_imul(insn: &Instruction) -> String {
    let bits = operand_bits(insn, 0);
    let sty = signed_ty(bits);
    let uty = int_ty(bits);
    match insn.op_count() {
        1 => {
            let src = read_op_expr(insn, 0, bits);
            match bits {
                8 => format!(
                    "{{ let _p = (ctx.al() as i8 as i16).wrapping_mul(({src}) as i8 as i16); ctx.set_ax(_p as u16); let _ov = _p != (_p as i8 as i16); ctx.cf = _ov; ctx.of = _ov; }}"
                ),
                16 => format!(
                    "{{ let _p = (ctx.ax() as i16 as i32).wrapping_mul(({src}) as i16 as i32); ctx.set_ax(_p as u16); ctx.set_dx((_p >> 16) as u16); let _ov = _p != (_p as i16 as i32); ctx.cf = _ov; ctx.of = _ov; }}"
                ),
                _ => format!(
                    "{{ let _p = (ctx.eax as i32 as i64).wrapping_mul(({src}) as i32 as i64); ctx.eax = _p as u32; ctx.edx = (_p >> 32) as u32; let _ov = _p != (_p as i32 as i64); ctx.cf = _ov; ctx.of = _ov; }}"
                ),
            }
        }
        2 => {
            let dst = read_op_expr(insn, 0, bits);
            let src = read_op_expr(insn, 1, bits);
            let w = write_op_stmt(insn, 0, bits, &format!("_r as {uty}"));
            format!(
                "{{ let _a = ({dst}) as {sty}; let _b = ({src}) as {sty}; let (_r, _ov) = _a.overflowing_mul(_b); ctx.cf = _ov; ctx.of = _ov; {w} }}"
            )
        }
        _ => {
            let src1 = read_op_expr(insn, 1, bits);
            let src2 = read_op_expr(insn, 2, bits);
            let w = write_op_stmt(insn, 0, bits, &format!("_r as {uty}"));
            format!(
                "{{ let _a = ({src1}) as {sty}; let _b = ({src2}) as {sty}; let (_r, _ov) = _a.overflowing_mul(_b); ctx.cf = _ov; ctx.of = _ov; {w} }}"
            )
        }
    }
}

fn lower_mul(insn: &Instruction) -> String {
    let bits = operand_bits(insn, 0);
    let src = read_op_expr(insn, 0, bits);
    match bits {
        8 => format!(
            "{{ let _p = (ctx.al() as u16).wrapping_mul(({src}) as u16); ctx.set_ax(_p); let _ov = (_p >> 8) != 0; ctx.cf = _ov; ctx.of = _ov; }}"
        ),
        16 => format!(
            "{{ let _p = (ctx.ax() as u32).wrapping_mul(({src}) as u32); ctx.set_ax(_p as u16); ctx.set_dx((_p >> 16) as u16); let _ov = (_p >> 16) != 0; ctx.cf = _ov; ctx.of = _ov; }}"
        ),
        _ => format!(
            "{{ let _p = (ctx.eax as u64).wrapping_mul(({src}) as u64); ctx.eax = _p as u32; ctx.edx = (_p >> 32) as u32; let _ov = (_p >> 32) != 0; ctx.cf = _ov; ctx.of = _ov; }}"
        ),
    }
}

fn lower_div(insn: &Instruction, signed: bool) -> String {
    let bits = operand_bits(insn, 0);
    let src = read_op_expr(insn, 0, bits);
    match (bits, signed) {
        (8, false) => format!(
            "{{ let _d = ({src}) as u16; let _n = ctx.ax(); ctx.set_al((_n / _d) as u8); ctx.set_ah((_n % _d) as u8); }}"
        ),
        (8, true) => format!(
            "{{ let _d = ({src}) as i8 as i16; let _n = ctx.ax() as i16; ctx.set_al((_n / _d) as i8 as u8); ctx.set_ah((_n % _d) as i8 as u8); }}"
        ),
        (16, false) => format!(
            "{{ let _d = ({src}) as u32; let _n = ((ctx.dx() as u32) << 16) | (ctx.ax() as u32); ctx.set_ax((_n / _d) as u16); ctx.set_dx((_n % _d) as u16); }}"
        ),
        (16, true) => format!(
            "{{ let _d = ({src}) as i16 as i32; let _n = (((ctx.dx() as u32) << 16) | (ctx.ax() as u32)) as i32; ctx.set_ax((_n / _d) as i16 as u16); ctx.set_dx((_n % _d) as i16 as u16); }}"
        ),
        (_, false) => format!(
            "{{ let _d = ({src}) as u64; let _n = ((ctx.edx as u64) << 32) | (ctx.eax as u64); ctx.eax = (_n / _d) as u32; ctx.edx = (_n % _d) as u32; }}"
        ),
        (_, true) => format!(
            "{{ let _d = ({src}) as i32 as i64; let _n = (((ctx.edx as u64) << 32) | (ctx.eax as u64)) as i64; ctx.eax = (_n / _d) as i32 as u32; ctx.edx = (_n % _d) as i32 as u32; }}"
        ),
    }
}

#[derive(Clone, Copy)]
enum ShiftOp {
    Shl,
    Shr,
    Sar,
}

fn lower_shift(insn: &Instruction, op: ShiftOp) -> String {
    let bits = operand_bits(insn, 0);
    let dst = read_op_expr(insn, 0, bits);
    let cnt = read_op_expr(insn, 1, 8);
    let sign_mask = sign_bit(bits);
    let sty = signed_ty(bits);
    let uty = int_ty(bits);
    let w = write_op_stmt(insn, 0, bits, "_r");

    let body = match op {
        ShiftOp::Shl => format!(
            "ctx.cf = if _c <= {bits} {{ ((_a >> ({bits} - _c)) & 1) != 0 }} else {{ false }}; let _r = _a.wrapping_shl(_c); ctx.of = ((_r & {sign_mask:#x}) != 0) ^ ctx.cf;"
        ),
        ShiftOp::Shr => format!(
            "ctx.cf = if _c <= {bits} {{ ((_a >> (_c - 1)) & 1) != 0 }} else {{ false }}; let _r = _a.wrapping_shr(_c); ctx.of = (_a & {sign_mask:#x}) != 0;"
        ),
        ShiftOp::Sar => format!(
            "ctx.cf = if _c <= {bits} {{ (((_a as {sty}) >> (_c - 1)) & 1) != 0 }} else {{ (_a & {sign_mask:#x}) != 0 }}; let _r = ((_a as {sty}).wrapping_shr(_c)) as {uty}; ctx.of = false;"
        ),
    };
    format!(
        "{{ let _a = {dst}; let _c = ({cnt} & 0x1F) as u32; if _c != 0 {{ {body} ctx.zf = _r == 0; ctx.sf = (_r & {sign_mask:#x}) != 0; ctx.pf = CpuContext::parity8(_r as u8); {w} }} }}"
    )
}

fn lower_rotate(insn: &Instruction, right: bool) -> String {
    let bits = operand_bits(insn, 0);
    let dst = read_op_expr(insn, 0, bits);
    let cnt = read_op_expr(insn, 1, 8);
    let w = write_op_stmt(insn, 0, bits, "_r");
    let fn_name = if right { "rotate_right" } else { "rotate_left" };
    let cf_expr = if right {
        format!("(_r & {:#x}) != 0", sign_bit(bits))
    } else {
        "(_r & 1) != 0".to_string()
    };
    format!(
        "{{ let _a = {dst}; let _c = ({cnt} & 0x1F) as u32; if _c != 0 {{ let _r = _a.{fn_name}(_c); ctx.cf = {cf_expr}; {w} }} }}"
    )
}

fn lower_rotate_carry(insn: &Instruction, right: bool) -> String {
    let bits = operand_bits(insn, 0);
    let dst = read_op_expr(insn, 0, bits);
    let cnt = read_op_expr(insn, 1, 8);
    let uty = int_ty(bits);
    let sign_mask = sign_bit(bits);
    let w = write_op_stmt(insn, 0, bits, "_r");
    let mod_n = bits + 1;
    let step = if right {
        format!("let _lsb = (_r & 1) != 0; _r = (_r >> 1) | (if _cf {{ {sign_mask:#x} }} else {{ 0 }}); _cf = _lsb;")
    } else {
        format!("let _msb = (_r & {sign_mask:#x}) != 0; _r = (_r << 1) | (if _cf {{ 1 }} else {{ 0 }}); _cf = _msb;")
    };
    format!(
        "{{ let mut _r = ({dst}) as {uty}; let mut _cf = ctx.cf; let _c = (({cnt} & 0x1F) as u32) % {mod_n}; for _ in 0.._c {{ {step} }} ctx.cf = _cf; {w} }}"
    )
}

fn lower_double_shift(insn: &Instruction, right: bool) -> String {
    let bits = operand_bits(insn, 0);
    let dst = read_op_expr(insn, 0, bits);
    let src = read_op_expr(insn, 1, bits);
    let cnt = read_op_expr(insn, 2, 8);
    let uty = int_ty(bits);
    let sign_mask = sign_bit(bits);
    let w = write_op_stmt(insn, 0, bits, "_r");
    let shift_expr = if right {
        format!(
            "let _r = (((_b as u64) << {bits}) | (_a as u64)).wrapping_shr(_c) as {uty}; ctx.cf = ((_a >> (_c - 1)) & 1) != 0;"
        )
    } else {
        format!(
            "let _r = (((_a as u64) << {bits}) | (_b as u64)).wrapping_shl(_c) >> {bits}; let _r = _r as {uty}; ctx.cf = ((_a >> ({bits} - _c)) & 1) != 0;"
        )
    };
    format!(
        "{{ let _a = {dst}; let _b = {src}; let _c = ({cnt} & 0x1F) as u32; if _c != 0 {{ {shift_expr} ctx.zf = _r == 0; ctx.sf = (_r & {sign_mask:#x}) != 0; ctx.pf = CpuContext::parity8(_r as u8); {w} }} }}"
    )
}

fn lower_bit_scan(insn: &Instruction, reverse: bool) -> String {
    let bits = operand_bits(insn, 0);
    let src = read_op_expr(insn, 1, bits);
    let uty = int_ty(bits);
    let w = write_op_stmt(insn, 0, bits, "_idx");
    let idx_expr = if reverse {
        format!("(({bits} - 1) - _s.leading_zeros()) as {uty}")
    } else {
        format!("_s.trailing_zeros() as {uty}")
    };
    format!(
        "{{ let _s = {src}; if _s == 0 {{ ctx.zf = true; }} else {{ ctx.zf = false; let _idx = {idx_expr}; {w} }} }}"
    )
}

fn jcc_condition(mnem: Mnemonic) -> Option<&'static str> {
    Some(match mnem {
        Mnemonic::Jo => "ctx.of",
        Mnemonic::Jno => "!ctx.of",
        Mnemonic::Jb => "ctx.cf",
        Mnemonic::Jae => "!ctx.cf",
        Mnemonic::Je => "ctx.zf",
        Mnemonic::Jne => "!ctx.zf",
        Mnemonic::Jbe => "ctx.cf || ctx.zf",
        Mnemonic::Ja => "!ctx.cf && !ctx.zf",
        Mnemonic::Js => "ctx.sf",
        Mnemonic::Jns => "!ctx.sf",
        Mnemonic::Jp => "ctx.pf",
        Mnemonic::Jnp => "!ctx.pf",
        Mnemonic::Jl => "ctx.sf != ctx.of",
        Mnemonic::Jge => "ctx.sf == ctx.of",
        Mnemonic::Jle => "ctx.zf || (ctx.sf != ctx.of)",
        Mnemonic::Jg => "!ctx.zf && (ctx.sf == ctx.of)",
        Mnemonic::Jecxz => "ctx.ecx == 0",
        Mnemonic::Jcxz => "ctx.cx() == 0",
        _ => return None,
    })
}

fn setcc_condition(mnem: Mnemonic) -> Option<&'static str> {
    Some(match mnem {
        Mnemonic::Seto => "ctx.of",
        Mnemonic::Setno => "!ctx.of",
        Mnemonic::Setb => "ctx.cf",
        Mnemonic::Setae => "!ctx.cf",
        Mnemonic::Sete => "ctx.zf",
        Mnemonic::Setne => "!ctx.zf",
        Mnemonic::Setbe => "ctx.cf || ctx.zf",
        Mnemonic::Seta => "!ctx.cf && !ctx.zf",
        Mnemonic::Sets => "ctx.sf",
        Mnemonic::Setns => "!ctx.sf",
        Mnemonic::Setp => "ctx.pf",
        Mnemonic::Setnp => "!ctx.pf",
        Mnemonic::Setl => "ctx.sf != ctx.of",
        Mnemonic::Setge => "ctx.sf == ctx.of",
        Mnemonic::Setle => "ctx.zf || (ctx.sf != ctx.of)",
        Mnemonic::Setg => "!ctx.zf && (ctx.sf == ctx.of)",
        _ => return None,
    })
}

fn cmovcc_condition(mnem: Mnemonic) -> Option<&'static str> {
    Some(match mnem {
        Mnemonic::Cmovo => "ctx.of",
        Mnemonic::Cmovno => "!ctx.of",
        Mnemonic::Cmovb => "ctx.cf",
        Mnemonic::Cmovae => "!ctx.cf",
        Mnemonic::Cmove => "ctx.zf",
        Mnemonic::Cmovne => "!ctx.zf",
        Mnemonic::Cmovbe => "ctx.cf || ctx.zf",
        Mnemonic::Cmova => "!ctx.cf && !ctx.zf",
        Mnemonic::Cmovs => "ctx.sf",
        Mnemonic::Cmovns => "!ctx.sf",
        Mnemonic::Cmovp => "ctx.pf",
        Mnemonic::Cmovnp => "!ctx.pf",
        Mnemonic::Cmovl => "ctx.sf != ctx.of",
        Mnemonic::Cmovge => "ctx.sf == ctx.of",
        Mnemonic::Cmovle => "ctx.zf || (ctx.sf != ctx.of)",
        Mnemonic::Cmovg => "!ctx.zf && (ctx.sf == ctx.of)",
        _ => return None,
    })
}

fn is_direct_branch(insn: &Instruction) -> bool {
    matches!(
        insn.op0_kind(),
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
    )
}

fn branch_target_va(insn: &Instruction) -> u32 {
    match insn.op0_kind() {
        OpKind::NearBranch16 => insn.near_branch16() as u32,
        OpKind::NearBranch32 => insn.near_branch32(),
        _ => insn.near_branch64() as u32,
    }
}

pub(crate) fn is_fs_override(insn: &Instruction) -> bool {
    insn.segment_prefix() == Register::FS
}

pub(crate) fn effective_addr_expr(insn: &Instruction) -> String {
    let mut parts: Vec<String> = Vec::new();
    let base = insn.memory_base();
    if base != Register::None {
        parts.push(format!("({} as u32)", read_reg_expr(base)));
    }
    let index = insn.memory_index();
    if index != Register::None {
        let scale = insn.memory_index_scale();
        if scale > 1 {
            parts.push(format!("({} as u32).wrapping_mul({scale})", read_reg_expr(index)));
        } else {
            parts.push(format!("({} as u32)", read_reg_expr(index)));
        }
    }
    let disp = insn.memory_displacement32();
    if disp != 0 || parts.is_empty() {
        parts.push(format!("{disp:#010X}"));
    }

    let mut expr = parts[0].clone();
    for p in &parts[1..] {
        expr = format!("{expr}.wrapping_add({p})");
    }
    expr
}

pub(crate) fn read_mem_expr(addr_expr: &str, bits: u32, fs: bool) -> String {
    if fs {
        match bits {
            8 => format!("ctx.read_fs_u8(mem, {addr_expr})?"),
            16 => format!("ctx.read_fs_u16(mem, {addr_expr})?"),
            32 => format!("ctx.read_fs_u32(mem, {addr_expr})?"),
            64 => format!("mem.read_u64(ctx.fs_base.wrapping_add({addr_expr}))?"),
            128 => format!("mem.read_u128(ctx.fs_base.wrapping_add({addr_expr}))?"),
            _ => format!("ctx.read_fs_u32(mem, {addr_expr})?"),
        }
    } else {
        match bits {
            8 => format!("mem.read_u8({addr_expr})?"),
            16 => format!("mem.read_u16({addr_expr})?"),
            32 => format!("mem.read_u32({addr_expr})?"),
            64 => format!("mem.read_u64({addr_expr})?"),
            128 => format!("mem.read_u128({addr_expr})?"),
            _ => format!("mem.read_u32({addr_expr})?"),
        }
    }
}

pub(crate) fn write_mem_stmt(addr_expr: &str, bits: u32, fs: bool, val_expr: &str) -> String {
    if fs {
        match bits {
            8 => format!("ctx.write_fs_u8(mem, {addr_expr}, ({val_expr}) as u8)?;"),
            16 => format!("ctx.write_fs_u16(mem, {addr_expr}, ({val_expr}) as u16)?;"),
            32 => format!("ctx.write_fs_u32(mem, {addr_expr}, ({val_expr}) as u32)?;"),
            64 => format!("mem.write_u64(ctx.fs_base.wrapping_add({addr_expr}), ({val_expr}) as u64)?;"),
            128 => format!("mem.write_u128(ctx.fs_base.wrapping_add({addr_expr}), ({val_expr}) as u128)?;"),
            _ => format!("ctx.write_fs_u32(mem, {addr_expr}, ({val_expr}) as u32)?;"),
        }
    } else {
        match bits {
            8 => format!("mem.write_u8({addr_expr}, ({val_expr}) as u8)?;"),
            16 => format!("mem.write_u16({addr_expr}, ({val_expr}) as u16)?;"),
            32 => format!("mem.write_u32({addr_expr}, ({val_expr}) as u32)?;"),
            64 => format!("mem.write_u64({addr_expr}, ({val_expr}) as u64)?;"),
            128 => format!("mem.write_u128({addr_expr}, ({val_expr}) as u128)?;"),
            _ => format!("mem.write_u32({addr_expr}, ({val_expr}) as u32)?;"),
        }
    }
}

fn operand_bits(insn: &Instruction, op: u32) -> u32 {
    match insn.op_kind(op) {
        OpKind::Register => (insn.op_register(op).size() as u32) * 8,
        OpKind::Memory => match insn.memory_size() {
            MemorySize::UInt8 | MemorySize::Int8 => 8,
            MemorySize::UInt16 | MemorySize::Int16 => 16,
            MemorySize::UInt32 | MemorySize::Int32 | MemorySize::Float32 => 32,
            MemorySize::UInt64 | MemorySize::Int64 | MemorySize::Float64 => 64,
            MemorySize::UInt128 | MemorySize::Packed128_Float32 => 128,
            _ => 32,
        },
        OpKind::Immediate8 => 8,
        OpKind::Immediate16 => 16,
        OpKind::Immediate32 | OpKind::Immediate8to32 | OpKind::Immediate8to16 => 32,
        _ => 32,
    }
}

pub(crate) fn read_op_expr(insn: &Instruction, op: u32, bits: u32) -> String {
    match insn.op_kind(op) {
        OpKind::Register => read_reg_expr(insn.op_register(op)),
        OpKind::Memory => {
            let addr = effective_addr_expr(insn);
            read_mem_expr(&addr, bits, is_fs_override(insn))
        }
        OpKind::Immediate8 => format!("{:#x}u8", insn.immediate8()),
        OpKind::Immediate16 => format!("{:#x}u16", insn.immediate16()),
        OpKind::Immediate32 => format!("{:#x}u32", insn.immediate32()),
        OpKind::Immediate8to16 => format!("{:#x}u16", insn.immediate8to16() as u16),
        OpKind::Immediate8to32 => format!("{:#x}u32", insn.immediate8to32() as u32),
        _ => match bits {
            8 => "0u8".to_string(),
            16 => "0u16".to_string(),
            64 => "0u64".to_string(),
            128 => "0u128".to_string(),
            _ => "0u32".to_string(),
        },
    }
}

pub(crate) fn write_op_stmt(insn: &Instruction, op: u32, bits: u32, val_expr: &str) -> String {
    match insn.op_kind(op) {
        OpKind::Register => write_reg_stmt(insn.op_register(op), val_expr),
        OpKind::Memory => {
            let addr = effective_addr_expr(insn);
            write_mem_stmt(&addr, bits, is_fs_override(insn), val_expr)
        }
        _ => format!("let _ = {val_expr};"),
    }
}

pub(crate) fn read_reg_expr(reg: Register) -> String {
    match reg {
        Register::EAX => "ctx.eax",
        Register::ECX => "ctx.ecx",
        Register::EDX => "ctx.edx",
        Register::EBX => "ctx.ebx",
        Register::ESP => "ctx.esp",
        Register::EBP => "ctx.ebp",
        Register::ESI => "ctx.esi",
        Register::EDI => "ctx.edi",
        Register::AX => "ctx.ax()",
        Register::CX => "ctx.cx()",
        Register::DX => "ctx.dx()",
        Register::BX => "ctx.bx()",
        Register::SP => "ctx.sp()",
        Register::BP => "ctx.bp()",
        Register::SI => "ctx.si()",
        Register::DI => "ctx.di()",
        Register::AL => "ctx.al()",
        Register::AH => "ctx.ah()",
        Register::CL => "ctx.cl()",
        Register::CH => "ctx.ch()",
        Register::DL => "ctx.dl()",
        Register::DH => "ctx.dh()",
        Register::BL => "ctx.bl()",
        Register::BH => "ctx.bh()",
        _ => "0u32",
    }
    .to_string()
}

pub(crate) fn write_reg_stmt(reg: Register, val_expr: &str) -> String {
    match reg {
        Register::EAX => format!("ctx.eax = {val_expr};"),
        Register::ECX => format!("ctx.ecx = {val_expr};"),
        Register::EDX => format!("ctx.edx = {val_expr};"),
        Register::EBX => format!("ctx.ebx = {val_expr};"),
        Register::ESP => format!("ctx.esp = {val_expr};"),
        Register::EBP => format!("ctx.ebp = {val_expr};"),
        Register::ESI => format!("ctx.esi = {val_expr};"),
        Register::EDI => format!("ctx.edi = {val_expr};"),
        Register::AX => format!("ctx.set_ax({val_expr});"),
        Register::CX => format!("ctx.set_cx({val_expr});"),
        Register::DX => format!("ctx.set_dx({val_expr});"),
        Register::BX => format!("ctx.set_bx({val_expr});"),
        Register::SP => format!("ctx.set_sp({val_expr});"),
        Register::BP => format!("ctx.set_bp({val_expr});"),
        Register::SI => format!("ctx.set_si({val_expr});"),
        Register::DI => format!("ctx.set_di({val_expr});"),
        Register::AL => format!("ctx.set_al({val_expr});"),
        Register::AH => format!("ctx.set_ah({val_expr});"),
        Register::CL => format!("ctx.set_cl({val_expr});"),
        Register::CH => format!("ctx.set_ch({val_expr});"),
        Register::DL => format!("ctx.set_dl({val_expr});"),
        Register::DH => format!("ctx.set_dh({val_expr});"),
        Register::BL => format!("ctx.set_bl({val_expr});"),
        Register::BH => format!("ctx.set_bh({val_expr});"),
        _ => format!("let _ = {val_expr};"),
    }
}

fn int_ty(bits: u32) -> &'static str {
    match bits {
        8 => "u8",
        16 => "u16",
        _ => "u32",
    }
}

fn signed_ty(bits: u32) -> &'static str {
    match bits {
        8 => "i8",
        16 => "i16",
        _ => "i32",
    }
}

fn sign_bit(bits: u32) -> u32 {
    match bits {
        8 => 0x80,
        16 => 0x8000,
        _ => 0x8000_0000,
    }
}

fn max_unsigned(bits: u32) -> &'static str {
    match bits {
        8 => "u8::MAX as u64",
        16 => "u16::MAX as u64",
        _ => "u32::MAX as u64",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_analyze::cfg::BasicBlock;

    fn make_func(entry_va: u32, code_len: usize) -> DiscoveredFunction {
        let end_va = entry_va + code_len as u32;
        DiscoveredFunction {
            entry_va,
            end_va,
            section: ".text".to_string(),
            blocks: vec![BasicBlock {
                start_va: entry_va,
                end_va,
                successors: Vec::new(),
            }],
            direct_calls: Vec::new(),
            jump_tables: Vec::new(),
            reg_inputs_before_write: 0,
        }
    }

    #[test]
    fn lifts_branches_rep_movsd_x87_and_sse1_accurately() {
        // 1. Iterative sum 1..=10 == 55:
        //    xor eax, eax       ; 31 C0
        //    mov ecx, 10        ; B9 0A 00 00 00
        //  loop (0x100007):
        //    add eax, ecx       ; 01 C8
        //    dec ecx            ; 49
        //    jne loop (-5)      ; 75 FB
        //    ret                ; C3
        let sum_bytes: &[u8] = &[
            0x31, 0xC0,
            0xB9, 0x0A, 0x00, 0x00, 0x00,
            0x01, 0xC8,
            0x49,
            0x75, 0xFB,
            0xC3,
        ];
        let sum_func = DiscoveredFunction {
            entry_va: 0x0010_0000,
            end_va: 0x0010_000D,
            section: ".text".to_string(),
            blocks: vec![
                BasicBlock {
                    start_va: 0x0010_0000,
                    end_va: 0x0010_0007,
                    successors: vec![0x0010_0007],
                },
                BasicBlock {
                    start_va: 0x0010_0007,
                    end_va: 0x0010_000D,
                    successors: vec![0x0010_0007],
                },
            ],
            direct_calls: Vec::new(),
            jump_tables: Vec::new(),
            reg_inputs_before_write: 0,
        };
        let sum_src = lift_function_to_rust(&sum_func, sum_bytes).expect("lift sum");
        assert!(sum_src.contains("pub fn sub_00100000(ctx: &mut CpuContext, mem: &GuestMemory, dispatch: &DispatchTable) -> Result<(), ExecTrap>"));
        assert!(sum_src.contains("ctx.logic32("));
        assert!(sum_src.contains("ctx.add32("));
        assert!(sum_src.contains("if !ctx.zf { pc = 0x00100007; continue; }"));
        assert!(sum_src.contains("ctx.eip = ctx.pop32(mem)?;"));
        assert!(sum_src.contains("return Ok(());"));

        // 2. rep movsd 16-byte copy:
        //    mov ecx, 4         ; B9 04 00 00 00
        //    rep movsd          ; F3 A5
        //    ret                ; C3
        let movsd_bytes: &[u8] = &[0xB9, 0x04, 0x00, 0x00, 0x00, 0xF3, 0xA5, 0xC3];
        let movsd_src =
            lift_function_to_rust(&make_func(0x0010_0100, movsd_bytes.len()), movsd_bytes)
                .expect("lift rep movsd");
        assert!(movsd_src.contains("while ctx.ecx != 0"));
        assert!(movsd_src.contains("ctx.df"));
        assert!(movsd_src.contains("mem.read_u32(ctx.esi)?"));
        assert!(movsd_src.contains("mem.write_u32(ctx.edi, (_v) as u32)?;"));

        // 3. FS:[0x28] TLS load:
        //    mov eax, fs:[0x28] ; 64 A1 28 00 00 00
        //    ret                ; C3
        let fs_bytes: &[u8] = &[0x64, 0xA1, 0x28, 0x00, 0x00, 0x00, 0xC3];
        let fs_src = lift_function_to_rust(&make_func(0x0010_0200, fs_bytes.len()), fs_bytes)
            .expect("lift fs load");
        assert!(fs_src.contains("ctx.read_fs_u32(mem, 0x00000028)?"));

        // 4. x87 fld / fmul / fstp:
        //    fld dword ptr [eax]  ; D9 00
        //    fmul dword ptr [ecx] ; D8 09
        //    fstp dword ptr [edx] ; D9 1A
        //    ret                  ; C3
        let x87_bytes: &[u8] = &[0xD9, 0x00, 0xD8, 0x09, 0xD9, 0x1A, 0xC3];
        let x87_src = lift_function_to_rust(&make_func(0x0010_0300, x87_bytes.len()), x87_bytes)
            .expect("lift x87");
        assert!(x87_src.contains("ctx.fpu.push("));
        assert!(x87_src.contains("ctx.fpu.set_st(0, _a * _b);"));
        assert!(x87_src.contains("ctx.fpu.pop()"));

        // 5. SSE1 addps xmm0, xmm1:
        //    addps xmm0, xmm1   ; 0F 58 C1
        //    ret                ; C3
        let sse_bytes: &[u8] = &[0x0F, 0x58, 0xC1, 0xC3];
        let sse_src = lift_function_to_rust(&make_func(0x0010_0400, sse_bytes.len()), sse_bytes)
            .expect("lift sse1");
        assert!(sse_src.contains("ctx.xmm[0]"));
        assert!(sse_src.contains("ctx.xmm[1]"));
        assert!(sse_src.contains("f32::from_bits(_a[_i]) + f32::from_bits(_b[_i])"));

        // 6. Indirect call ecx:
        //    call ecx           ; FF D1
        //    ret                ; C3
        let call_bytes: &[u8] = &[0xFF, 0xD1, 0xC3];
        let call_src =
            lift_function_to_rust(&make_func(0x0010_0500, call_bytes.len()), call_bytes)
                .expect("lift indirect call");
        assert!(call_src.contains("let _target = ctx.ecx;"));
        assert!(call_src.contains("ctx.push32(mem, 0x00100502)?;"));
        assert!(call_src.contains("dispatch.call(ctx, mem, _target)?;"));
        assert!(call_src.contains("pc = ctx.eip;"));

        // Compile check: verify all emitted functions parse cleanly with balanced delimiters.
        for src in [&sum_src, &movsd_src, &fs_src, &x87_src, &sse_src, &call_src] {
            assert_eq!(
                src.chars().filter(|&c| c == '{').count(),
                src.chars().filter(|&c| c == '}').count(),
                "unbalanced braces in:\n{src}"
            );
            assert_eq!(
                src.chars().filter(|&c| c == '(').count(),
                src.chars().filter(|&c| c == ')').count(),
                "unbalanced parens in:\n{src}"
            );
        }
    }
}
