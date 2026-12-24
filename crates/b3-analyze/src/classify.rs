//! `RW36Active` module span, `.csl` PowerPipe node, and Xbox section classifier.

use std::collections::{BTreeMap, BTreeSet};

use b3_runtime::symbols::{Abi, DefaultMode, SymbolDef, SymbolManifest};
use b3_xbe::{XbeImage, XbeSection};

use crate::cfg::DiscoveredFunction;

const SECTION_FLAG_EXECUTABLE: u32 = 0x0000_0004;
const KNOWN_EXEC_SECTIONS: &[&str] = &[
    ".text", "XMV", "DSOUND", "WMADEC", "DOLBY", "XONLINE", "XNET", "D3D", "XGRPH", "XPP",
];

const CSL_NODE_NAMES: &[&str] = &[
    "ImmInstance.csl",
    "XboxSubmitNoLight.csl",
    "XboxAtomicAllInOne.csl",
    "XboxWorldSectorAllInOne.csl",
];

const CSL_METHOD_SLOTS: &[(u32, &str)] = &[
    (0, "node_body"),
    (4, "node_init"),
    (8, "node_term"),
    (12, "pipeline_node_init"),
    (16, "pipeline_node_term"),
];

const RW36_RCS_PREFIX: &[u8] = b"$Id: //RenderWare/RW36Active/rwsdk/";
const NV097_SET_BEGIN_END_HEADER: [u8; 4] = 0x0004_17FCu32.to_le_bytes();

/// A RenderWare 3.6 (`RW36Active`) module discovered via its RCS `$Id$` tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RwModuleSpan {
    pub rcs_id_path: String,
    pub module_key: String,
    pub is_xbox_driver: bool,
    pub candidate_functions: Vec<u32>,
}

/// Complete symbol classification report produced from an XBE image and recovered functions.
#[derive(Clone, Debug)]
pub struct AnalysisReport {
    pub manifest: SymbolManifest,
    pub rw_modules: Vec<RwModuleSpan>,
    pub inline_pushbuffer_sites: Vec<u32>,
}

/// Classifies kernel imports, Xbox library sections, RenderWare `.csl` PowerPipe nodes,
/// `RW36Active` module spans, and inline `NV097_SET_BEGIN_END` pushbuffer sites.
#[must_use]
pub fn build_symbol_manifest(xbe: &XbeImage, funcs: &[DiscoveredFunction]) -> AnalysisReport {
    let func_sizes: BTreeMap<u32, u32> = funcs
        .iter()
        .map(|f| (f.entry_va, f.end_va.saturating_sub(f.entry_va)))
        .collect();

    let mut symbols_by_va: BTreeMap<u32, SymbolDef> = BTreeMap::new();

    // 1. Xbox library sections (D3D, DSOUND, XPP, XMV, XONLINE, XNET).
    classify_xbox_library_sections(xbe, funcs, &func_sizes, &mut symbols_by_va);

    // 2. Scan RW36Active RCS `$Id$` tags in .rdata/.data and associate candidate functions.
    let rw_modules = classify_rw36_modules(xbe, funcs, &func_sizes, &mut symbols_by_va);

    // 3. Scan .rdata/.data for `.csl` PowerPipe node definitions (higher priority names).
    classify_csl_powerpipe_nodes(xbe, &func_sizes, &mut symbols_by_va);

    // 4. Xbox kernel ordinal thunk imports.
    for imp in xbe.kernel_imports() {
        symbols_by_va.insert(
            imp.thunk_slot_va,
            SymbolDef {
                key: format!("xboxkrnl::ordinal_{}", imp.ordinal),
                va: imp.thunk_slot_va,
                size: 4,
                module: "xboxkrnl".to_string(),
                abi: Abi::Stdcall { stack_bytes: 0 },
                default_mode: DefaultMode::TrapStub,
            },
        );
    }

    // 5. Scan executable .text bytes for inline NV097_SET_BEGIN_END pushbuffer headers.
    let inline_pushbuffer_sites = scan_inline_pushbuffer_sites(xbe);

    AnalysisReport {
        manifest: SymbolManifest {
            symbols: symbols_by_va.into_values().collect(),
        },
        rw_modules,
        inline_pushbuffer_sites,
    }
}

fn xbox_section_classification(name: &str) -> Option<(&'static str, DefaultMode)> {
    match name {
        "D3D" => Some(("d3d8", DefaultMode::TrapStub)),
        "DSOUND" => Some(("dsound", DefaultMode::TrapStub)),
        "XPP" => Some(("xpp", DefaultMode::TrapStub)),
        "XMV" => Some(("xmv", DefaultMode::TrapStub)),
        "XONLINE" => Some(("xonline", DefaultMode::IntentionalStub)),
        "XNET" => Some(("xnet", DefaultMode::IntentionalStub)),
        _ => None,
    }
}

fn is_executable_section(sec: &XbeSection) -> bool {
    (sec.flags & SECTION_FLAG_EXECUTABLE) != 0 || KNOWN_EXEC_SECTIONS.contains(&sec.name.as_str())
}

fn is_data_section(sec: &XbeSection) -> bool {
    sec.name == ".rdata" || sec.name == ".data"
}

fn find_section_for_va(xbe: &XbeImage, va: u32) -> Option<&XbeSection> {
    xbe.sections().iter().find(|sec| {
        let end = sec.vaddr.saturating_add(sec.raw_size);
        va >= sec.vaddr && va < end
    })
}

fn is_exec_va(xbe: &XbeImage, va: u32) -> bool {
    va != 0
        && find_section_for_va(xbe, va).is_some_and(is_executable_section)
}

fn read_u32_va(xbe: &XbeImage, va: u32) -> Option<u32> {
    let bytes = xbe.slice_va(va, 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn classify_xbox_library_sections(
    xbe: &XbeImage,
    funcs: &[DiscoveredFunction],
    func_sizes: &BTreeMap<u32, u32>,
    symbols_by_va: &mut BTreeMap<u32, SymbolDef>,
) {
    let mut targets: BTreeSet<u32> = BTreeSet::new();

    for func in funcs {
        if xbox_section_classification(&func.section).is_some() {
            targets.insert(func.entry_va);
        }
        if func.section == ".text" {
            for &callee in &func.direct_calls {
                if find_section_for_va(xbe, callee)
                    .is_some_and(|sec| xbox_section_classification(&sec.name).is_some())
                {
                    targets.insert(callee);
                }
            }
        }
    }

    for va in targets {
        let Some(sec) = find_section_for_va(xbe, va) else {
            continue;
        };
        let Some((module, default_mode)) = xbox_section_classification(&sec.name) else {
            continue;
        };
        let size = func_sizes.get(&va).copied().unwrap_or(0);
        symbols_by_va.insert(
            va,
            SymbolDef {
                key: format!("{module}::sub_{va:08x}"),
                va,
                size,
                module: module.to_string(),
                abi: Abi::Cdecl,
                default_mode,
            },
        );
    }
}

fn classify_csl_powerpipe_nodes(
    xbe: &XbeImage,
    func_sizes: &BTreeMap<u32, u32>,
    symbols_by_va: &mut BTreeMap<u32, SymbolDef>,
) {
    // Locate all target `.csl` string VAs in .rdata/.data.
    let mut csl_string_vas: Vec<(u32, &str)> = Vec::new();
    for sec in xbe.sections().iter().filter(|s| is_data_section(s)) {
        let Some(bytes) = xbe.slice_va(sec.vaddr, sec.raw_size as usize) else {
            continue;
        };
        for &csl_name in CSL_NODE_NAMES {
            let needle = csl_name.as_bytes();
            let mut offset = 0usize;
            while offset + needle.len() <= bytes.len() {
                if let Some(pos) = find_subslice(&bytes[offset..], needle) {
                    let abs = offset + pos;
                    let after = abs + needle.len();
                    let null_terminated = after >= bytes.len() || bytes[after] == 0;
                    if null_terminated {
                        let node_name = csl_name.strip_suffix(".csl").unwrap_or(csl_name);
                        csl_string_vas.push((sec.vaddr.saturating_add(abs as u32), node_name));
                    }
                    offset = abs + needle.len();
                } else {
                    break;
                }
            }
        }
    }

    if csl_string_vas.is_empty() {
        return;
    }

    // Find referencing RxNodeDefinition structs: [name_ptr, editable, methods_struct, ...]
    for sec in xbe.sections().iter().filter(|s| is_data_section(s)) {
        let Some(bytes) = xbe.slice_va(sec.vaddr, sec.raw_size as usize) else {
            continue;
        };
        let aligned_len = bytes.len() & !3;
        for off in (0..aligned_len).step_by(4) {
            let ptr = u32::from_le_bytes([
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
            ]);
            let Some(&(_, node_name)) = csl_string_vas.iter().find(|&&(va, _)| va == ptr) else {
                continue;
            };

            let node_def_va = sec.vaddr.saturating_add(off as u32);
            let Some(methods_va) = read_u32_va(xbe, node_def_va.saturating_add(8)) else {
                continue;
            };
            if !find_section_for_va(xbe, methods_va).is_some_and(is_data_section) {
                continue;
            }

            // Read up to 5 method pointers at offsets +0..+16.
            let mut slot_fns: Vec<(&str, u32)> = Vec::new();
            let mut valid = true;
            for &(slot_off, slot_name) in CSL_METHOD_SLOTS {
                let Some(fn_va) = read_u32_va(xbe, methods_va.saturating_add(slot_off)) else {
                    valid = false;
                    break;
                };
                if fn_va == 0 {
                    continue;
                }
                if !is_exec_va(xbe, fn_va) {
                    valid = false;
                    break;
                }
                slot_fns.push((slot_name, fn_va));
            }

            if !valid || slot_fns.is_empty() {
                continue;
            }

            for (slot_name, fn_va) in slot_fns {
                let size = func_sizes.get(&fn_va).copied().unwrap_or(0);
                symbols_by_va.insert(
                    fn_va,
                    SymbolDef {
                        key: format!("rw::pipe_xbox::{node_name}::{slot_name}"),
                        va: fn_va,
                        size,
                        module: "rw::pipe_xbox".to_string(),
                        abi: Abi::Cdecl,
                        default_mode: DefaultMode::TrapStub,
                    },
                );
            }
        }
    }
}

fn classify_rw36_modules(
    xbe: &XbeImage,
    funcs: &[DiscoveredFunction],
    func_sizes: &BTreeMap<u32, u32>,
    symbols_by_va: &mut BTreeMap<u32, SymbolDef>,
) -> Vec<RwModuleSpan> {
    let mut modules: Vec<RwModuleSpan> = Vec::new();
    let mut seen_paths: BTreeSet<String> = BTreeSet::new();

    for sec in xbe.sections().iter().filter(|s| is_data_section(s)) {
        let Some(bytes) = xbe.slice_va(sec.vaddr, sec.raw_size as usize) else {
            continue;
        };
        let mut offset = 0usize;
        while offset + RW36_RCS_PREFIX.len() <= bytes.len() {
            let Some(pos) = find_subslice(&bytes[offset..], RW36_RCS_PREFIX) else {
                break;
            };
            let tag_start = offset + pos;
            let tag_va = sec.vaddr.saturating_add(tag_start as u32);
            let rel_start = tag_start + RW36_RCS_PREFIX.len();

            // Read relative path up to whitespace, `#`, `$`, or null byte.
            let rel_end = bytes[rel_start..]
                .iter()
                .position(|&b| b == 0 || b == b'$' || b == b'#' || b.is_ascii_whitespace())
                .map_or(bytes.len(), |idx| rel_start + idx);

            if let Ok(rel_path) = core::str::from_utf8(&bytes[rel_start..rel_end])
                && !rel_path.is_empty()
            {
                let rcs_id_path = format!("//RenderWare/RW36Active/rwsdk/{rel_path}");
                if seen_paths.insert(rcs_id_path.clone()) {
                    let module_key = derive_rw_module_key(rel_path);
                    let is_xbox_driver = is_rw_xbox_driver(rel_path);
                    let candidate_functions = find_functions_referencing_va(xbe, funcs, tag_va);

                    let default_mode = if is_xbox_driver {
                        DefaultMode::TrapStub
                    } else {
                        DefaultMode::Recompiled
                    };

                    for &fn_va in &candidate_functions {
                        symbols_by_va.entry(fn_va).or_insert_with(|| SymbolDef {
                            key: format!("{module_key}::sub_{fn_va:08x}"),
                            va: fn_va,
                            size: func_sizes.get(&fn_va).copied().unwrap_or(0),
                            module: module_key.clone(),
                            abi: Abi::Cdecl,
                            default_mode,
                        });
                    }

                    modules.push(RwModuleSpan {
                        rcs_id_path,
                        module_key,
                        is_xbox_driver,
                        candidate_functions,
                    });
                }
            }

            offset = rel_end.max(rel_start + 1);
        }
    }

    modules
}

fn derive_rw_module_key(rel_path: &str) -> String {
    let trimmed = rel_path.trim_start_matches('/').strip_prefix("src/").unwrap_or(rel_path.trim_start_matches('/'));
    let (dir, filename) = match trimmed.rsplit_once('/') {
        Some((d, f)) => (d, f),
        None => ("", trimmed),
    };
    let stem = filename
        .rsplit_once('.')
        .map_or(filename, |(s, _)| s);

    if dir.is_empty() {
        return format!("rw::{stem}");
    }

    let ns = if dir == "world/pipe/p2/xbox" || dir.ends_with("/pipe/p2/xbox") || dir.ends_with("/pipe/xbox") {
        "pipe_xbox".to_string()
    } else {
        dir.replace('/', "_")
    };

    format!("rw::{ns}::{stem}")
}

fn is_rw_xbox_driver(rel_path: &str) -> bool {
    let parts: Vec<&str> = rel_path.split('/').collect();
    if parts.len() <= 1 {
        return false;
    }
    parts[..parts.len() - 1]
        .iter()
        .any(|part| part.eq_ignore_ascii_case("xbox"))
}

fn find_functions_referencing_va(
    xbe: &XbeImage,
    funcs: &[DiscoveredFunction],
    target_va: u32,
) -> Vec<u32> {
    let needle = target_va.to_le_bytes();
    let mut result = Vec::new();
    for func in funcs {
        let len = func.end_va.saturating_sub(func.entry_va) as usize;
        if len < 4 {
            continue;
        }
        if let Some(bytes) = xbe.slice_va(func.entry_va, len)
            && find_subslice(bytes, &needle).is_some()
        {
            result.push(func.entry_va);
        }
    }
    result
}

fn scan_inline_pushbuffer_sites(xbe: &XbeImage) -> Vec<u32> {
    let mut sites = Vec::new();
    for sec in xbe.sections().iter().filter(|s| s.name == ".text") {
        let Some(bytes) = xbe.slice_va(sec.vaddr, sec.raw_size as usize) else {
            continue;
        };
        let mut offset = 0usize;
        while offset + 4 <= bytes.len() {
            if let Some(pos) = find_subslice(&bytes[offset..], &NV097_SET_BEGIN_END_HEADER) {
                let abs = offset + pos;
                sites.push(sec.vaddr.saturating_add(abs as u32));
                offset = abs + 4;
            } else {
                break;
            }
        }
    }
    sites
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::BasicBlock;
    use b3_xbe::{RETAIL_ENTRY_XOR, RETAIL_THUNK_XOR, XBE_MAGIC};

    fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn write_section_header(
        buf: &mut [u8],
        sh_off: usize,
        flags: u32,
        vaddr: u32,
        vsize: u32,
        raw_addr: u32,
        raw_size: u32,
        name_va: u32,
    ) {
        put_u32(buf, sh_off, flags);
        put_u32(buf, sh_off + 0x04, vaddr);
        put_u32(buf, sh_off + 0x08, vsize);
        put_u32(buf, sh_off + 0x0C, raw_addr);
        put_u32(buf, sh_off + 0x10, raw_size);
        put_u32(buf, sh_off + 0x14, name_va);
    }

    #[test]
    fn classifies_xbox_sections_csl_nodes_and_rw36_driver_vs_portable_modules() {
        const BASE_ADDR: u32 = 0x0001_0000;
        const SIZE_OF_HEADERS: u32 = 0x1000;
        const SECTION_HEADERS_VA: u32 = BASE_ADDR + 0x0200;
        const NAMES_VA: u32 = BASE_ADDR + 0x0400;

        // Sections: .text, .rdata, D3D, DSOUND, XPP, XMV, XONLINE, XNET
        const TEXT_VA: u32 = 0x0010_0000;
        const TEXT_RAW: u32 = 0x1000;
        const TEXT_SIZE: u32 = 0x0200;

        const RDATA_VA: u32 = 0x0011_0000;
        const RDATA_RAW: u32 = 0x1200;
        const RDATA_SIZE: u32 = 0x0400;

        const D3D_VA: u32 = 0x0012_0000;
        const D3D_RAW: u32 = 0x1600;
        const D3D_SIZE: u32 = 0x0100;

        const DSOUND_VA: u32 = 0x0013_0000;
        const DSOUND_RAW: u32 = 0x1700;
        const DSOUND_SIZE: u32 = 0x0100;

        const XPP_VA: u32 = 0x0014_0000;
        const XPP_RAW: u32 = 0x1800;
        const XPP_SIZE: u32 = 0x0100;

        const XMV_VA: u32 = 0x0015_0000;
        const XMV_RAW: u32 = 0x1900;
        const XMV_SIZE: u32 = 0x0100;

        const XONLINE_VA: u32 = 0x0016_0000;
        const XONLINE_RAW: u32 = 0x1A00;
        const XONLINE_SIZE: u32 = 0x0100;

        const XNET_VA: u32 = 0x0017_0000;
        const XNET_RAW: u32 = 0x1B00;
        const XNET_SIZE: u32 = 0x0100;

        const SIZE_OF_IMAGE: u32 = (XNET_VA - BASE_ADDR) + 0x1000;
        const THUNK_VA: u32 = RDATA_VA;

        let total_len = (XNET_RAW + XNET_SIZE) as usize;
        let mut raw = vec![0u8; total_len];

        raw[0..4].copy_from_slice(XBE_MAGIC);
        put_u32(&mut raw, 0x104, BASE_ADDR);
        put_u32(&mut raw, 0x108, SIZE_OF_HEADERS);
        put_u32(&mut raw, 0x10C, SIZE_OF_IMAGE);
        put_u32(&mut raw, 0x118, 0);
        put_u32(&mut raw, 0x11C, 8);
        put_u32(&mut raw, 0x120, SECTION_HEADERS_VA);
        put_u32(&mut raw, 0x128, TEXT_VA ^ RETAIL_ENTRY_XOR);
        put_u32(&mut raw, 0x12C, 0);
        put_u32(&mut raw, 0x158, THUNK_VA ^ RETAIL_THUNK_XOR);

        let sections = [
            (".text", SECTION_FLAG_EXECUTABLE, TEXT_VA, TEXT_RAW, TEXT_SIZE),
            (".rdata", 0, RDATA_VA, RDATA_RAW, RDATA_SIZE),
            ("D3D", SECTION_FLAG_EXECUTABLE, D3D_VA, D3D_RAW, D3D_SIZE),
            ("DSOUND", SECTION_FLAG_EXECUTABLE, DSOUND_VA, DSOUND_RAW, DSOUND_SIZE),
            ("XPP", SECTION_FLAG_EXECUTABLE, XPP_VA, XPP_RAW, XPP_SIZE),
            ("XMV", SECTION_FLAG_EXECUTABLE, XMV_VA, XMV_RAW, XMV_SIZE),
            ("XONLINE", SECTION_FLAG_EXECUTABLE, XONLINE_VA, XONLINE_RAW, XONLINE_SIZE),
            ("XNET", SECTION_FLAG_EXECUTABLE, XNET_VA, XNET_RAW, XNET_SIZE),
        ];

        let mut name_cursor = (NAMES_VA - BASE_ADDR) as usize;
        let sh_base = (SECTION_HEADERS_VA - BASE_ADDR) as usize;
        for (i, &(name, flags, vaddr, raw_addr, raw_size)) in sections.iter().enumerate() {
            let name_va = BASE_ADDR + name_cursor as u32;
            raw[name_cursor..name_cursor + name.len()].copy_from_slice(name.as_bytes());
            raw[name_cursor + name.len()] = 0;
            name_cursor += name.len() + 1;
            write_section_header(
                &mut raw,
                sh_base + i * 56,
                flags,
                vaddr,
                0x1000,
                raw_addr,
                raw_size,
                name_va,
            );
        }

        // Kernel thunk table at RDATA_VA + 0x00: ordinals 187, 219, then null.
        put_u32(&mut raw, RDATA_RAW as usize, 0x8000_0000 | 187);
        put_u32(&mut raw, RDATA_RAW as usize + 4, 0x8000_0000 | 219);
        put_u32(&mut raw, RDATA_RAW as usize + 8, 0);

        // .csl node string at RDATA_VA + 0x40.
        let csl_str_va = RDATA_VA + 0x40;
        let csl_str = b"XboxAtomicAllInOne.csl\0";
        raw[(RDATA_RAW + 0x40) as usize..(RDATA_RAW + 0x40) as usize + csl_str.len()]
            .copy_from_slice(csl_str);

        // RxNodeDefinition struct at RDATA_VA + 0x80: [name_ptr, editable, methods_struct].
        let methods_va = RDATA_VA + 0xA0;
        put_u32(&mut raw, (RDATA_RAW + 0x80) as usize, csl_str_va);
        put_u32(&mut raw, (RDATA_RAW + 0x84) as usize, 0);
        put_u32(&mut raw, (RDATA_RAW + 0x88) as usize, methods_va);

        // Methods struct at RDATA_VA + 0xA0: nodeBody, nodeInit, nodeTerm, pipelineNodeInit, pipelineNodeTerm.
        let node_body_va = TEXT_VA + 0x40;
        let node_init_va = TEXT_VA + 0x50;
        let node_term_va = TEXT_VA + 0x60;
        let pipe_init_va = TEXT_VA + 0x70;
        let pipe_term_va = TEXT_VA + 0x80;
        put_u32(&mut raw, (RDATA_RAW + 0xA0) as usize, node_body_va);
        put_u32(&mut raw, (RDATA_RAW + 0xA4) as usize, node_init_va);
        put_u32(&mut raw, (RDATA_RAW + 0xA8) as usize, node_term_va);
        put_u32(&mut raw, (RDATA_RAW + 0xAC) as usize, pipe_init_va);
        put_u32(&mut raw, (RDATA_RAW + 0xB0) as usize, pipe_term_va);

        // RW36Active RCS $Id$ tags at RDATA_VA + 0x100, +0x180, +0x200.
        let driver_tag_va = RDATA_VA + 0x100;
        let driver_tag = b"$Id: //RenderWare/RW36Active/rwsdk/driver/xbox/xbraster.c#4 $\0";
        raw[(RDATA_RAW + 0x100) as usize..(RDATA_RAW + 0x100) as usize + driver_tag.len()]
            .copy_from_slice(driver_tag);

        let pipe_tag_va = RDATA_VA + 0x180;
        let pipe_tag =
            b"$Id: //RenderWare/RW36Active/rwsdk/world/pipe/p2/xbox/nodeXBoxAtomicAllInOne.c#2 $\0";
        raw[(RDATA_RAW + 0x180) as usize..(RDATA_RAW + 0x180) as usize + pipe_tag.len()]
            .copy_from_slice(pipe_tag);

        let portable_tag_va = RDATA_VA + 0x200;
        let portable_tag = b"$Id: //RenderWare/RW36Active/rwsdk/src/plcore/bamatrix.c#9 $\0";
        raw[(RDATA_RAW + 0x200) as usize..(RDATA_RAW + 0x200) as usize + portable_tag.len()]
            .copy_from_slice(portable_tag);

        // Embed references to driver_tag_va and portable_tag_va inside two .text functions,
        // and embed an inline NV097_SET_BEGIN_END pushbuffer header (0x000417FC LE) at TEXT_VA + 0x14.
        let pushbuf_site_va = TEXT_VA + 0x14;
        put_u32(&mut raw, (TEXT_RAW + 0x14) as usize, 0x0004_17FC);

        let driver_fn_va = TEXT_VA + 0xA0;
        put_u32(&mut raw, (TEXT_RAW + 0xA1) as usize, driver_tag_va);

        let portable_fn_va = TEXT_VA + 0xC0;
        put_u32(&mut raw, (TEXT_RAW + 0xC1) as usize, portable_tag_va);

        let xbe = XbeImage::parse(raw).expect("synthetic XBE should parse");

        let make_func = |entry_va: u32, end_va: u32, section: &str, direct_calls: Vec<u32>| {
            DiscoveredFunction {
                entry_va,
                end_va,
                section: section.to_string(),
                blocks: vec![BasicBlock {
                    start_va: entry_va,
                    end_va,
                    successors: Vec::new(),
                }],
                direct_calls,
                jump_tables: Vec::new(),
                reg_inputs_before_write: 0,
            }
        };

        let funcs = vec![
            make_func(
                TEXT_VA,
                TEXT_VA + 0x20,
                ".text",
                vec![D3D_VA + 0x10, DSOUND_VA + 0x10, XPP_VA + 0x10, XMV_VA + 0x10],
            ),
            make_func(node_body_va, node_body_va + 0x10, ".text", Vec::new()),
            make_func(driver_fn_va, driver_fn_va + 0x10, ".text", Vec::new()),
            make_func(portable_fn_va, portable_fn_va + 0x10, ".text", Vec::new()),
            make_func(XONLINE_VA + 0x20, XONLINE_VA + 0x30, "XONLINE", Vec::new()),
            make_func(XNET_VA + 0x20, XNET_VA + 0x30, "XNET", Vec::new()),
        ];

        let report = build_symbol_manifest(&xbe, &funcs);

        // 1. Kernel imports.
        let k187 = report.manifest.by_key("xboxkrnl::ordinal_187").unwrap();
        assert_eq!(k187.va, THUNK_VA);
        assert_eq!(k187.default_mode, DefaultMode::TrapStub);
        assert_eq!(k187.abi, Abi::Stdcall { stack_bytes: 0 });
        assert!(report.manifest.by_key("xboxkrnl::ordinal_219").is_some());

        // 2. Xbox library section targets.
        for (expected_key, expected_va, expected_mode) in [
            ("d3d8::sub_00120010", D3D_VA + 0x10, DefaultMode::TrapStub),
            ("dsound::sub_00130010", DSOUND_VA + 0x10, DefaultMode::TrapStub),
            ("xpp::sub_00140010", XPP_VA + 0x10, DefaultMode::TrapStub),
            ("xmv::sub_00150010", XMV_VA + 0x10, DefaultMode::TrapStub),
            (
                "xonline::sub_00160020",
                XONLINE_VA + 0x20,
                DefaultMode::IntentionalStub,
            ),
            (
                "xnet::sub_00170020",
                XNET_VA + 0x20,
                DefaultMode::IntentionalStub,
            ),
        ] {
            let sym = report
                .manifest
                .by_key(expected_key)
                .unwrap_or_else(|| panic!("missing symbol {expected_key}"));
            assert_eq!(sym.va, expected_va);
            assert_eq!(sym.default_mode, expected_mode);
        }

        // 3. `.csl` PowerPipe node method symbols.
        for (expected_key, expected_va) in [
            ("rw::pipe_xbox::XboxAtomicAllInOne::node_body", node_body_va),
            ("rw::pipe_xbox::XboxAtomicAllInOne::node_init", node_init_va),
            ("rw::pipe_xbox::XboxAtomicAllInOne::node_term", node_term_va),
            (
                "rw::pipe_xbox::XboxAtomicAllInOne::pipeline_node_init",
                pipe_init_va,
            ),
            (
                "rw::pipe_xbox::XboxAtomicAllInOne::pipeline_node_term",
                pipe_term_va,
            ),
        ] {
            let sym = report
                .manifest
                .by_key(expected_key)
                .unwrap_or_else(|| panic!("missing symbol {expected_key}"));
            assert_eq!(sym.va, expected_va);
            assert_eq!(sym.default_mode, DefaultMode::TrapStub);
        }

        // 4. RW36Active module spans and driver vs portable classification.
        assert_eq!(report.rw_modules.len(), 3);

        let driver = report
            .rw_modules
            .iter()
            .find(|m| m.module_key == "rw::driver_xbox::xbraster")
            .unwrap();
        assert!(driver.is_xbox_driver);
        assert_eq!(driver.candidate_functions, vec![driver_fn_va]);
        assert_eq!(
            report.manifest.by_va(driver_fn_va).unwrap().default_mode,
            DefaultMode::TrapStub
        );

        let pipe = report
            .rw_modules
            .iter()
            .find(|m| m.module_key == "rw::pipe_xbox::nodeXBoxAtomicAllInOne")
            .unwrap();
        assert!(pipe.is_xbox_driver);

        let portable = report
            .rw_modules
            .iter()
            .find(|m| m.module_key == "rw::plcore::bamatrix")
            .unwrap();
        assert!(!portable.is_xbox_driver);
        assert_eq!(portable.candidate_functions, vec![portable_fn_va]);
        assert_eq!(
            report.manifest.by_va(portable_fn_va).unwrap().default_mode,
            DefaultMode::Recompiled
        );

        // 5. Inline NV097_SET_BEGIN_END pushbuffer site.
        assert_eq!(report.inline_pushbuffer_sites, vec![pushbuf_site_va]);

        // Ensure pipe_tag_va was actually referenced cleanly as unused check.
        let _ = pipe_tag_va;
    }
}
