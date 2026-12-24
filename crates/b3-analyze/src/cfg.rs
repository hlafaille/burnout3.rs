//! `iced-x86` function boundary discovery and basic-block CFG recovery.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use b3_xbe::{XbeImage, XbeSection};
use iced_x86::{
    Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess,
    OpKind, Register,
};

pub use crate::jumptable::JumpTable;
use crate::jumptable::resolve_jump_table;

const SECTION_FLAG_EXECUTABLE: u32 = 0x0000_0004;
const KNOWN_EXEC_SECTIONS: &[&str] = &[
    ".text", "XMV", "DSOUND", "WMADEC", "DOLBY", "XONLINE", "XNET", "D3D", "XGRPH", "XPP",
];

/// A single-entry, single-exit basic block inside a discovered function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BasicBlock {
    pub start_va: u32,
    pub end_va: u32,
    pub successors: Vec<u32>,
}

/// A discovered function with its recovered basic blocks, direct calls, jump tables,
/// and entry-block register-input bitmask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredFunction {
    pub entry_va: u32,
    pub end_va: u32,
    pub section: String,
    pub blocks: Vec<BasicBlock>,
    pub direct_calls: Vec<u32>,
    pub jump_tables: Vec<JumpTable>,
    /// Bitmask of general-purpose registers read before being written in the entry block:
    /// bit 0 = `ECX`, bit 1 = `EDX`, bit 2 = `EAX`, bit 3 = `EBX`, bit 4 = `ESI`, bit 5 = `EDI`.
    pub reg_inputs_before_write: u8,
}

/// Analyzes all executable sections in `xbe` and returns recovered functions sorted by `entry_va`.
#[must_use]
pub fn analyze_executable_sections(xbe: &XbeImage) -> Vec<DiscoveredFunction> {
    let exec_sections: Vec<&XbeSection> = xbe
        .sections()
        .iter()
        .filter(|sec| is_executable_section(sec) && sec.raw_size > 0)
        .collect();

    if exec_sections.is_empty() {
        return Vec::new();
    }

    let seeds = collect_function_seeds(xbe, &exec_sections);
    let mut info_factory = InstructionInfoFactory::new();
    let mut functions = Vec::with_capacity(seeds.len());

    for entry_va in seeds {
        let Some(sec) = find_exec_section(entry_va, &exec_sections) else {
            continue;
        };
        if let Some(func) = recover_function(xbe, sec, entry_va, &mut info_factory) {
            functions.push(func);
        }
    }

    functions
}

const KNOWN_DATA_SECTIONS: &[&str] = &[
    ".rdata", ".data", ".data1", "XON_RD", "$$XTIMAGE", "$$XSIMAGE", ".XTLID",
];

fn is_executable_section(sec: &XbeSection) -> bool {
    if KNOWN_DATA_SECTIONS.contains(&sec.name.as_str()) {
        return false;
    }
    (sec.flags & SECTION_FLAG_EXECUTABLE) != 0 || KNOWN_EXEC_SECTIONS.contains(&sec.name.as_str())
}

fn section_exec_end(sec: &XbeSection) -> u32 {
    sec.vaddr.saturating_add(sec.raw_size)
}

fn find_exec_section<'a>(va: u32, exec_sections: &[&'a XbeSection]) -> Option<&'a XbeSection> {
    exec_sections
        .iter()
        .copied()
        .find(|sec| va >= sec.vaddr && va < section_exec_end(sec))
}

fn collect_function_seeds(xbe: &XbeImage, exec_sections: &[&XbeSection]) -> BTreeSet<u32> {
    let mut seeds = BTreeSet::new();

    // 1. Entry point.
    let ep = xbe.entry_point_va();
    if find_exec_section(ep, exec_sections).is_some() {
        seeds.insert(ep);
    }

    // 2. Direct E8 CALL targets and post-CC/90 `55 8B EC` prologues in executable sections.
    for sec in exec_sections {
        let Some(bytes) = xbe.slice_va(sec.vaddr, sec.raw_size as usize) else {
            continue;
        };

        // Decode linearly to collect E8 relative CALL targets.
        let mut decoder = Decoder::with_ip(32, bytes, u64::from(sec.vaddr), DecoderOptions::NONE);
        let mut insn = Instruction::default();
        while decoder.can_decode() {
            decoder.decode_out(&mut insn);
            if insn.is_invalid() {
                continue;
            }
            if insn.flow_control() == FlowControl::Call && insn.op0_kind() == OpKind::NearBranch32
            {
                let target = insn.near_branch32();
                if find_exec_section(target, exec_sections).is_some() {
                    seeds.insert(target);
                }
            } else if insn.mnemonic() == Mnemonic::Push && insn.op0_kind() == OpKind::Immediate32 {
                let candidate = insn.immediate32();
                if let Some(target_sec) = find_exec_section(candidate, exec_sections)
                    && is_plausible_code_target(xbe, target_sec, candidate)
                {
                    seeds.insert(candidate);
                }
            } else if insn.mnemonic() == Mnemonic::Mov && insn.op1_kind() == OpKind::Immediate32 {
                let candidate = insn.immediate32();
                if let Some(target_sec) = find_exec_section(candidate, exec_sections)
                    && is_plausible_code_target(xbe, target_sec, candidate)
                {
                    seeds.insert(candidate);
                }
            }
        }

        // Scan for `55 8B EC` prologues at section start or immediately after 0xCC / 0x90 padding.
        if bytes.len() >= 3 {
            for i in 0..=bytes.len() - 3 {
                if bytes[i] == 0x55 && bytes[i + 1] == 0x8B && bytes[i + 2] == 0xEC {
                    let after_pad = i == 0 || bytes[i - 1] == 0xCC || bytes[i - 1] == 0x90;
                    if after_pad {
                        seeds.insert(sec.vaddr.saturating_add(i as u32));
                    }
                }
            }
        }
    }

    // 3. Aligned 32-bit pointers in .rdata/.data landing inside executable sections.
    for sec in xbe.sections() {
        if sec.name != ".rdata" && sec.name != ".data" {
            continue;
        }
        let Some(bytes) = xbe.slice_va(sec.vaddr, sec.raw_size as usize) else {
            continue;
        };
        let aligned_len = bytes.len() & !3;
        for chunk in bytes[..aligned_len].chunks_exact(4) {
            let candidate = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let Some(target_sec) = find_exec_section(candidate, exec_sections) else {
                continue;
            };
            if is_plausible_code_target(xbe, target_sec, candidate) {
                seeds.insert(candidate);
            }
        }
    }

    seeds
}

fn is_plausible_code_target(xbe: &XbeImage, sec: &XbeSection, va: u32) -> bool {
    let remaining = section_exec_end(sec).saturating_sub(va) as usize;
    let window = remaining.min(15);
    let Some(bytes) = xbe.slice_va(va, window) else {
        return false;
    };
    if bytes.is_empty() || bytes[0] == 0xCC {
        return false;
    }
    if bytes.len() >= 2 && bytes[0] == 0x00 && bytes[1] == 0x00 {
        return false;
    }
    let mut decoder = Decoder::with_ip(32, bytes, u64::from(va), DecoderOptions::NONE);
    let insn = decoder.decode();
    !insn.is_invalid()
}

fn recover_function(
    xbe: &XbeImage,
    sec: &XbeSection,
    entry_va: u32,
    info_factory: &mut InstructionInfoFactory,
) -> Option<DiscoveredFunction> {
    let exec_start = sec.vaddr;
    let exec_end = section_exec_end(sec);
    let sec_bytes = xbe.slice_va(exec_start, sec.raw_size as usize)?;

    // Worklist stores (start_va, context_insns_for_jump_table_slicing).
    let mut worklist: VecDeque<(u32, Vec<Instruction>)> = VecDeque::new();
    let mut visited_starts: BTreeSet<u32> = BTreeSet::new();
    let mut leaders: BTreeSet<u32> = BTreeSet::new();
    let mut insns_by_va: BTreeMap<u32, Instruction> = BTreeMap::new();
    let mut direct_calls: BTreeSet<u32> = BTreeSet::new();
    let mut jump_tables_by_va: BTreeMap<u32, JumpTable> = BTreeMap::new();

    leaders.insert(entry_va);
    worklist.push_back((entry_va, Vec::new()));

    while let Some((start_va, mut slice_ctx)) = worklist.pop_front() {
        if start_va < exec_start || start_va >= exec_end {
            continue;
        }
        if !visited_starts.insert(start_va) {
            continue;
        }

        let start_off = (start_va - exec_start) as usize;
        let mut decoder = Decoder::with_ip(
            32,
            &sec_bytes[start_off..],
            u64::from(start_va),
            DecoderOptions::NONE,
        );
        let mut insn = Instruction::default();

        while decoder.can_decode() {
            decoder.decode_out(&mut insn);
            if insn.is_invalid() {
                break;
            }
            let va = insn.ip32();
            if insns_by_va.contains_key(&va) {
                leaders.insert(va);
                break;
            }

            insns_by_va.insert(va, insn);
            slice_ctx.push(insn);

            match insn.flow_control() {
                FlowControl::Next => continue,
                FlowControl::Return | FlowControl::Interrupt | FlowControl::Exception => break,
                FlowControl::UnconditionalBranch => {
                    if insn.op0_kind() == OpKind::NearBranch32 {
                        let target = insn.near_branch32();
                        if target >= exec_start && target < exec_end {
                            leaders.insert(target);
                            worklist.push_back((target, Vec::new()));
                        }
                    }
                    break;
                }
                FlowControl::IndirectBranch => {
                    if let Some(jt) =
                        resolve_jump_table(xbe, exec_start, exec_end, &slice_ctx, &insn)
                    {
                        for &target in &jt.targets {
                            leaders.insert(target);
                            worklist.push_back((target, Vec::new()));
                        }
                        jump_tables_by_va.entry(jt.jmp_insn_va).or_insert(jt);
                    }
                    break;
                }
                FlowControl::ConditionalBranch => {
                    if insn.op0_kind() == OpKind::NearBranch32 {
                        let target = insn.near_branch32();
                        if target >= exec_start && target < exec_end {
                            leaders.insert(target);
                            worklist.push_back((target, Vec::new()));
                        }
                    }
                    let fallthrough = insn.next_ip32();
                    if fallthrough >= exec_start && fallthrough < exec_end {
                        leaders.insert(fallthrough);
                        // Carry recent instructions across conditional-branch fallthrough so
                        // `cmp reg, imm; ja default; jmp [reg*4 + table]` remains visible to
                        // jump-table backward slicing even though `ja` splits the basic block.
                        worklist.push_back((fallthrough, slice_ctx));
                    }
                    break;
                }
                FlowControl::Call => {
                    if insn.op0_kind() == OpKind::NearBranch32 {
                        direct_calls.insert(insn.near_branch32());
                    }
                    let fallthrough = insn.next_ip32();
                    if fallthrough >= exec_start && fallthrough < exec_end {
                        leaders.insert(fallthrough);
                        worklist.push_back((fallthrough, Vec::new()));
                    }
                    break;
                }
                FlowControl::IndirectCall => {
                    let fallthrough = insn.next_ip32();
                    if fallthrough >= exec_start && fallthrough < exec_end {
                        leaders.insert(fallthrough);
                        worklist.push_back((fallthrough, Vec::new()));
                    }
                    break;
                }
                _ => break,
            }
        }
    }

    if insns_by_va.is_empty() {
        return None;
    }

    // Build basic blocks from leaders and decoded instructions.
    let mut blocks = Vec::new();
    let mut entry_block_insns = Vec::new();

    for &block_start in &leaders {
        let Some(&first) = insns_by_va.get(&block_start) else {
            continue;
        };

        let mut cur_va = first.ip32();
        let mut end_va = first.next_ip32();
        let mut successors = Vec::new();
        let is_entry_block = block_start == entry_va;

        loop {
            let Some(&insn) = insns_by_va.get(&cur_va) else {
                break;
            };
            if is_entry_block {
                entry_block_insns.push(insn);
            }
            end_va = insn.next_ip32();

            match insn.flow_control() {
                FlowControl::Return | FlowControl::Interrupt | FlowControl::Exception => break,
                FlowControl::UnconditionalBranch => {
                    if insn.op0_kind() == OpKind::NearBranch32 {
                        let target = insn.near_branch32();
                        if target >= exec_start && target < exec_end {
                            push_unique(&mut successors, target);
                        }
                    }
                    break;
                }
                FlowControl::IndirectBranch => {
                    if let Some(jt) = jump_tables_by_va.get(&insn.ip32()) {
                        for &target in &jt.targets {
                            push_unique(&mut successors, target);
                        }
                    }
                    break;
                }
                FlowControl::ConditionalBranch => {
                    if insn.op0_kind() == OpKind::NearBranch32 {
                        let target = insn.near_branch32();
                        if target >= exec_start && target < exec_end {
                            push_unique(&mut successors, target);
                        }
                    }
                    let fallthrough = insn.next_ip32();
                    if fallthrough >= exec_start && fallthrough < exec_end {
                        push_unique(&mut successors, fallthrough);
                    }
                    break;
                }
                FlowControl::Call | FlowControl::IndirectCall => {
                    let fallthrough = insn.next_ip32();
                    if fallthrough >= exec_start && fallthrough < exec_end {
                        push_unique(&mut successors, fallthrough);
                    }
                    break;
                }
                FlowControl::Next => {
                    let next_va = insn.next_ip32();
                    if leaders.contains(&next_va) {
                        if next_va >= exec_start && next_va < exec_end {
                            push_unique(&mut successors, next_va);
                        }
                        break;
                    }
                    if insns_by_va.contains_key(&next_va) {
                        cur_va = next_va;
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }

        blocks.push(BasicBlock {
            start_va: block_start,
            end_va,
            successors,
        });
    }

    let end_va = blocks.iter().map(|b| b.end_va).max().unwrap_or(entry_va);
    let reg_inputs_before_write = compute_reg_inputs_before_write(&entry_block_insns, info_factory);

    Some(DiscoveredFunction {
        entry_va,
        end_va,
        section: sec.name.clone(),
        blocks,
        direct_calls: direct_calls.into_iter().collect(),
        jump_tables: jump_tables_by_va.into_values().collect(),
        reg_inputs_before_write,
    })
}

fn push_unique(vec: &mut Vec<u32>, va: u32) {
    if !vec.contains(&va) {
        vec.push(va);
    }
}

fn reg_input_bit(reg: Register) -> Option<u8> {
    match reg.full_register32() {
        Register::ECX => Some(0),
        Register::EDX => Some(1),
        Register::EAX => Some(2),
        Register::EBX => Some(3),
        Register::ESI => Some(4),
        Register::EDI => Some(5),
        _ => None,
    }
}

fn is_self_zeroing(insn: &Instruction) -> bool {
    matches!(insn.mnemonic(), Mnemonic::Xor | Mnemonic::Sub)
        && insn.op0_kind() == OpKind::Register
        && insn.op1_kind() == OpKind::Register
        && insn.op0_register() == insn.op1_register()
}

fn compute_reg_inputs_before_write(
    entry_block_insns: &[Instruction],
    info_factory: &mut InstructionInfoFactory,
) -> u8 {
    let mut inputs_mask: u8 = 0;
    let mut written_mask: u8 = 0;

    for insn in entry_block_insns {
        if is_self_zeroing(insn) {
            if let Some(bit) = reg_input_bit(insn.op0_register()) {
                written_mask |= 1 << bit;
            }
            continue;
        }

        let info = info_factory.info(insn);
        let mut insn_writes: u8 = 0;

        for used in info.used_registers() {
            let Some(bit) = reg_input_bit(used.register()) else {
                continue;
            };
            let mask = 1 << bit;
            let (reads, writes) = match used.access() {
                OpAccess::Read | OpAccess::CondRead => (true, false),
                OpAccess::Write | OpAccess::CondWrite => (false, true),
                OpAccess::ReadWrite | OpAccess::ReadCondWrite => (true, true),
                _ => (false, false),
            };
            if reads && (written_mask & mask) == 0 {
                inputs_mask |= mask;
            }
            if writes {
                insn_writes |= mask;
            }
        }

        written_mask |= insn_writes;
    }

    inputs_mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_xbe::{RETAIL_ENTRY_XOR, RETAIL_THUNK_XOR, XBE_MAGIC};

    fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn build_xbe_with_switch_and_fastcall() -> XbeImage {
        const BASE_ADDR: u32 = 0x0001_0000;
        const SIZE_OF_HEADERS: u32 = 0x1000;
        const SECTION_HEADERS_VA: u32 = BASE_ADDR + 0x0200;
        const SECTION_NAME_TEXT_VA: u32 = BASE_ADDR + 0x0280;
        const SECTION_NAME_RDATA_VA: u32 = BASE_ADDR + 0x0290;

        const TEXT_VA: u32 = 0x001D_0000;
        const TEXT_VSIZE: u32 = 0x1000;
        const TEXT_RAW_ADDR: u32 = 0x1000;
        const TEXT_RAW_SIZE: u32 = 0x0200;

        const RDATA_VA: u32 = 0x001E_0000;
        const RDATA_VSIZE: u32 = 0x1000;
        const RDATA_RAW_ADDR: u32 = 0x1200;
        const RDATA_RAW_SIZE: u32 = 0x0200;

        const THUNK_VA: u32 = RDATA_VA;
        const JUMP_TABLE_VA: u32 = RDATA_VA + 0x0040;
        const SIZE_OF_IMAGE: u32 = RDATA_VA - BASE_ADDR + RDATA_VSIZE;

        const ENTRY_VA: u32 = TEXT_VA + 0x0000;
        const FASTCALL_VA: u32 = TEXT_VA + 0x0020;
        const SWITCH_VA: u32 = TEXT_VA + 0x0040;

        let mut raw = vec![0u8; (RDATA_RAW_ADDR + RDATA_RAW_SIZE) as usize];

        raw[0..4].copy_from_slice(XBE_MAGIC);
        put_u32(&mut raw, 0x104, BASE_ADDR);
        put_u32(&mut raw, 0x108, SIZE_OF_HEADERS);
        put_u32(&mut raw, 0x10C, SIZE_OF_IMAGE);
        put_u32(&mut raw, 0x118, 0); // cert
        put_u32(&mut raw, 0x11C, 2); // num_sections
        put_u32(&mut raw, 0x120, SECTION_HEADERS_VA);
        put_u32(&mut raw, 0x128, ENTRY_VA ^ RETAIL_ENTRY_XOR);
        put_u32(&mut raw, 0x12C, 0); // tls
        put_u32(&mut raw, 0x158, THUNK_VA ^ RETAIL_THUNK_XOR);

        // Section names.
        let text_name_off = (SECTION_NAME_TEXT_VA - BASE_ADDR) as usize;
        raw[text_name_off..text_name_off + 6].copy_from_slice(b".text\0");
        let rdata_name_off = (SECTION_NAME_RDATA_VA - BASE_ADDR) as usize;
        raw[rdata_name_off..rdata_name_off + 7].copy_from_slice(b".rdata\0");

        // .text (executable).
        let sh0 = (SECTION_HEADERS_VA - BASE_ADDR) as usize;
        put_u32(&mut raw, sh0, SECTION_FLAG_EXECUTABLE);
        put_u32(&mut raw, sh0 + 0x04, TEXT_VA);
        put_u32(&mut raw, sh0 + 0x08, TEXT_VSIZE);
        put_u32(&mut raw, sh0 + 0x0C, TEXT_RAW_ADDR);
        put_u32(&mut raw, sh0 + 0x10, TEXT_RAW_SIZE);
        put_u32(&mut raw, sh0 + 0x14, SECTION_NAME_TEXT_VA);

        // .rdata (non-executable).
        let sh1 = sh0 + 56;
        put_u32(&mut raw, sh1, 0);
        put_u32(&mut raw, sh1 + 0x04, RDATA_VA);
        put_u32(&mut raw, sh1 + 0x08, RDATA_VSIZE);
        put_u32(&mut raw, sh1 + 0x0C, RDATA_RAW_ADDR);
        put_u32(&mut raw, sh1 + 0x10, RDATA_RAW_SIZE);
        put_u32(&mut raw, sh1 + 0x14, SECTION_NAME_RDATA_VA);

        // Null-terminated empty thunk table at .rdata + 0.
        put_u32(&mut raw, RDATA_RAW_ADDR as usize, 0);

        // Fill .text with INT3 padding.
        let text_base = TEXT_RAW_ADDR as usize;
        raw[text_base..text_base + TEXT_RAW_SIZE as usize].fill(0xCC);

        // Entry function at TEXT_VA + 0x00: calls FASTCALL_VA and SWITCH_VA, then returns.
        //   55                push ebp
        //   8B EC             mov ebp, esp
        //   E8 18 00 00 00    call FASTCALL_VA (0x001D_0020 from next_ip 0x001D_0008)
        //   E8 33 00 00 00    call SWITCH_VA   (0x001D_0040 from next_ip 0x001D_000D)
        //   5D                pop ebp
        //   C3                ret
        let entry_code: [u8; 15] = [
            0x55, 0x8B, 0xEC, //
            0xE8, 0x18, 0x00, 0x00, 0x00, //
            0xE8, 0x33, 0x00, 0x00, 0x00, //
            0x5D, //
            0xC3, //
        ];
        raw[text_base..text_base + entry_code.len()].copy_from_slice(&entry_code);

        // Fastcall function at TEXT_VA + 0x20: reads ECX and EDX before writing, returns EAX = ECX + EDX.
        //   8D 04 11          lea eax, [ecx+edx]
        //   C3                ret
        let fastcall_off = text_base + (FASTCALL_VA - TEXT_VA) as usize;
        raw[fastcall_off..fastcall_off + 4].copy_from_slice(&[0x8D, 0x04, 0x11, 0xC3]);

        // Switch function at TEXT_VA + 0x40:
        //   0x40: 83 F8 03                    cmp eax, 3
        //   0x43: 77 20                       ja default (0x65)
        //   0x45: FF 24 85 <JUMP_TABLE_VA>    jmp dword ptr [eax*4 + JUMP_TABLE_VA]
        //   0x4C: B8 01 00 00 00 C3           case0 (0x4C): mov eax, 1; ret
        //   0x52: B8 02 00 00 00 C3           case1 (0x52): mov eax, 2; ret
        //   0x58: B8 03 00 00 00 C3           case2 (0x58): mov eax, 3; ret
        //   0x5E: B8 04 00 00 00 C3           case3 (0x5E): mov eax, 4; ret
        //   0x64: 90                          nop
        //   0x65: 33 C0 C3                    default (0x65): xor eax, eax; ret
        let sw_off = text_base + (SWITCH_VA - TEXT_VA) as usize;
        let jt_bytes = JUMP_TABLE_VA.to_le_bytes();
        let switch_code: &[u8] = &[
            0x83, 0xF8, 0x03, // cmp eax, 3
            0x77, 0x20, // ja +0x20 -> 0x65
            0xFF, 0x24, 0x85, jt_bytes[0], jt_bytes[1], jt_bytes[2], jt_bytes[3], // jmp [eax*4 + table]
            0xB8, 0x01, 0x00, 0x00, 0x00, 0xC3, // case 0
            0xB8, 0x02, 0x00, 0x00, 0x00, 0xC3, // case 1
            0xB8, 0x03, 0x00, 0x00, 0x00, 0xC3, // case 2
            0xB8, 0x04, 0x00, 0x00, 0x00, 0xC3, // case 3
            0x90, // pad
            0x33, 0xC0, 0xC3, // default
        ];
        raw[sw_off..sw_off + switch_code.len()].copy_from_slice(switch_code);

        // Jump table in .rdata with 4 case targets.
        let jt_off = (RDATA_RAW_ADDR + (JUMP_TABLE_VA - RDATA_VA)) as usize;
        let targets = [
            SWITCH_VA + 0x0C,
            SWITCH_VA + 0x12,
            SWITCH_VA + 0x18,
            SWITCH_VA + 0x1E,
        ];
        for (i, &t) in targets.iter().enumerate() {
            put_u32(&mut raw, jt_off + i * 4, t);
        }

        XbeImage::parse(raw).expect("synthetic XBE should parse")
    }

    #[test]
    fn recovers_cfg_blocks_switch_jump_table_and_unwritten_reg_inputs() {
        let xbe = build_xbe_with_switch_and_fastcall();
        let funcs = analyze_executable_sections(&xbe);

        let sw = funcs.iter().find(|f| !f.jump_tables.is_empty()).unwrap();
        assert_eq!(sw.jump_tables[0].targets.len(), 4);
        assert_eq!(sw.jump_tables[0].table_va, 0x001E_0040);
        // entry + jmp block + 4 cases + default = 7 basic blocks
        assert_eq!(sw.blocks.len(), 7);
        // EAX is read by `cmp eax, 3` before write.
        assert_ne!(sw.reg_inputs_before_write & (1 << 2), 0);

        let entry = funcs.iter().find(|f| f.entry_va == 0x001D_0000).unwrap();
        assert_eq!(entry.direct_calls, vec![0x001D_0020, 0x001D_0040]);

        let fastcall = funcs.iter().find(|f| f.entry_va == 0x001D_0020).unwrap();
        // Reads ECX (bit 0) and EDX (bit 1), writes EAX (bit 2).
        assert_eq!(fastcall.reg_inputs_before_write & 0b0000_0011, 0b0000_0011);
        assert_eq!(fastcall.reg_inputs_before_write & (1 << 2), 0);
    }
}
