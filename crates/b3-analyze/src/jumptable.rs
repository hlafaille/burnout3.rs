//! Switch jump-table resolution for x86 indirect jumps.

use b3_xbe::XbeImage;
use iced_x86::{Instruction, Mnemonic, OpKind, Register};

/// Maximum number of consecutive jump-table entries read when resolving a table.
const MAX_JUMP_TABLE_ENTRIES: usize = 256;

/// Resolved indirect jump table metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JumpTable {
    pub jmp_insn_va: u32,
    pub table_va: u32,
    pub targets: Vec<u32>,
}

/// Resolves an indexed indirect jump (`jmp dword ptr [reg*4 + table_va]` or
/// `jmp dword ptr [table_va + reg*4]`) into its table virtual address and case targets.
///
/// Backward-slices `block_insns` for a `cmp reg, imm` + `ja`/`jae` bounds check matching
/// the index register (`imm + 1` for `ja`, `imm` for `jae`). If no matching bounds check
/// is found, falls back to reading consecutive aligned `u32` entries inside
/// `[exec_start, exec_end)`, capped at [`MAX_JUMP_TABLE_ENTRIES`].
#[must_use]
pub fn resolve_jump_table(
    xbe: &XbeImage,
    exec_start: u32,
    exec_end: u32,
    block_insns: &[Instruction],
    jmp_insn: &Instruction,
) -> Option<JumpTable> {
    if jmp_insn.mnemonic() != Mnemonic::Jmp || jmp_insn.op0_kind() != OpKind::Memory {
        return None;
    }

    if jmp_insn.memory_base() != Register::None
        || jmp_insn.memory_index() == Register::None
        || jmp_insn.memory_index_scale() != 4
        || jmp_insn.memory_displ_size() == 0
    {
        return None;
    }

    let table_va = jmp_insn.memory_displacement32();
    if table_va == 0 {
        return None;
    }

    // Verify table start is readable in the XBE image.
    xbe.slice_va(table_va, 4)?;

    let index_reg = jmp_insn.memory_index().full_register32();
    let bound = find_switch_bound(block_insns, index_reg);
    let max_entries = bound
        .map(|n| n.min(MAX_JUMP_TABLE_ENTRIES))
        .unwrap_or(MAX_JUMP_TABLE_ENTRIES);

    let mut targets = Vec::new();
    for i in 0..max_entries {
        let offset = (i as u32).checked_mul(4)?;
        let entry_va = table_va.checked_add(offset)?;
        let Some(bytes) = xbe.slice_va(entry_va, 4) else {
            break;
        };
        let target = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if target < exec_start || target >= exec_end {
            break;
        }
        targets.push(target);
    }

    if targets.is_empty() {
        return None;
    }

    Some(JumpTable {
        jmp_insn_va: jmp_insn.ip32(),
        table_va,
        targets,
    })
}

/// Backward-slices `block_insns` for `cmp index_reg, imm` followed by `ja` or `jae`.
fn find_switch_bound(block_insns: &[Instruction], index_reg: Register) -> Option<usize> {
    let mut jcc_pos: Option<(usize, Mnemonic)> = None;

    for (idx, insn) in block_insns.iter().enumerate().rev() {
        let m = insn.mnemonic();
        if m == Mnemonic::Ja || m == Mnemonic::Jae {
            jcc_pos = Some((idx, m));
            break;
        }
    }

    let (jcc_idx, jcc_mnemonic) = jcc_pos?;

    for insn in block_insns[..jcc_idx].iter().rev() {
        if insn.mnemonic() != Mnemonic::Cmp {
            continue;
        }
        if insn.op0_kind() != OpKind::Register {
            continue;
        }
        if insn.op0_register().full_register32() != index_reg {
            continue;
        }
        let imm = match insn.op1_kind() {
            OpKind::Immediate8 => u64::from(insn.immediate8()),
            OpKind::Immediate8to32 => insn.immediate8to32() as u32 as u64,
            OpKind::Immediate16 => u64::from(insn.immediate16()),
            OpKind::Immediate32 => u64::from(insn.immediate32()),
            _ => continue,
        };
        let count = match jcc_mnemonic {
            Mnemonic::Ja => imm.saturating_add(1),
            Mnemonic::Jae => imm,
            _ => return None,
        };
        return usize::try_from(count).ok().filter(|&n| n > 0);
    }

    None
}
