//! 32-shard crate emitter for parallel `rustc` compilation of lifted x86 functions.

use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use b3_analyze::cfg::DiscoveredFunction;
use b3_xbe::XbeImage;

use crate::RecompError;
use crate::lifter::lift_function_to_rust;

/// Maximum number of lifted functions emitted into a single submodule `.rs` file.
pub const MAX_FUNCS_PER_MODULE: usize = 64;

/// Default number of lifted shard crates in the generated workspace.
pub const DEFAULT_SHARD_COUNT: usize = 32;

/// Emits a standalone Cargo workspace under `out_dir` containing `shard_count`
/// lifted crates (`b3-lifted-00`, `b3-lifted-01`, ..., hex formatted) and an
/// aggregator crate `b3-lifted-index` exposing `register_all(&mut DispatchTable)`.
///
/// Functions are sorted by `entry_va`, partitioned evenly across the shards,
/// and split internally into submodules of at most [`MAX_FUNCS_PER_MODULE`]
/// functions per file to maximize parallel `rustc` compilation.
pub fn emit_sharded_workspace(
    out_dir: &Path,
    xbe: &XbeImage,
    funcs: &[DiscoveredFunction],
    shard_count: usize,
) -> Result<(), RecompError> {
    if shard_count == 0 {
        return Err(RecompError("shard_count must be at least 1".to_string()));
    }

    fs::create_dir_all(out_dir)
        .map_err(|e| RecompError(format!("failed to create {}: {e}", out_dir.display())))?;

    let mut sorted: Vec<&DiscoveredFunction> = funcs.iter().collect();
    sorted.sort_by_key(|f| f.entry_va);

    let b3_runtime_path = resolve_b3_runtime_path();
    let b3_runtime_toml = format_toml_path(&b3_runtime_path);

    let total = sorted.len();
    let base = total / shard_count;
    let rem = total % shard_count;

    let mut shard_names = Vec::with_capacity(shard_count);
    let mut cursor = 0usize;

    for shard_idx in 0..shard_count {
        let count = base + usize::from(shard_idx < rem);
        let shard_funcs = &sorted[cursor..cursor + count];
        cursor += count;

        let crate_name = format!("b3-lifted-{shard_idx:02x}");
        emit_shard_crate(out_dir, &crate_name, xbe, shard_funcs)?;
        shard_names.push(crate_name);
    }

    emit_index_crate(out_dir, &shard_names)?;
    emit_workspace_cargo_toml(out_dir, &shard_names, &b3_runtime_toml)?;

    Ok(())
}

fn resolve_b3_runtime_path() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(crates_dir) = manifest_dir.parent() {
        return crates_dir.join("b3-runtime");
    }
    PathBuf::from("crates/b3-runtime")
}

fn format_toml_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn extract_func_code<'a>(
    xbe: &'a XbeImage,
    func: &DiscoveredFunction,
) -> Result<&'a [u8], RecompError> {
    let entry_va = func.entry_va;
    let base_va = func
        .blocks
        .iter()
        .map(|b| b.start_va)
        .min()
        .map_or(entry_va, |m| m.min(entry_va));

    let end_va = func
        .blocks
        .iter()
        .map(|b| b.end_va)
        .max()
        .map_or(func.end_va, |m| m.max(func.end_va));

    let len = end_va.saturating_sub(base_va) as usize;
    if len == 0 {
        return Err(RecompError(format!(
            "function {entry_va:#010x} has zero byte length"
        )));
    }

    xbe.slice_va(base_va, len).ok_or_else(|| {
        RecompError(format!(
            "function {entry_va:#010x} range [{base_va:#010x}, {end_va:#010x}) outside XBE sections"
        ))
    })
}

fn write_if_changed(path: &Path, contents: &str) -> Result<bool, RecompError> {
    if let Ok(existing) = fs::read(path)
        && existing == contents.as_bytes()
    {
        return Ok(false);
    }
    fs::write(path, contents)
        .map_err(|e| RecompError(format!("failed to write {}: {e}", path.display())))?;
    Ok(true)
}

fn emit_shard_crate(
    out_dir: &Path,
    crate_name: &str,
    xbe: &XbeImage,
    funcs: &[&DiscoveredFunction],
) -> Result<(), RecompError> {
    let shard_dir = out_dir.join(crate_name);
    let src_dir = shard_dir.join("src");
    fs::create_dir_all(&src_dir)
        .map_err(|e| RecompError(format!("failed to create {}: {e}", src_dir.display())))?;

    let mut shard_cargo = String::new();
    let _ = writeln!(shard_cargo, "[package]");
    let _ = writeln!(shard_cargo, "name = \"{crate_name}\"");
    let _ = writeln!(shard_cargo, "version = \"0.1.0\"");
    let _ = writeln!(shard_cargo, "edition = \"2024\"");
    let _ = writeln!(shard_cargo);
    let _ = writeln!(shard_cargo, "[dependencies]");
    let _ = writeln!(shard_cargo, "b3-runtime = {{ workspace = true }}");

    write_if_changed(&shard_dir.join("Cargo.toml"), &shard_cargo)?;

    let mut lib_rs = String::new();
    let _ = writeln!(lib_rs, "//! Auto-generated lifted shard `{crate_name}`.");
    let _ = writeln!(lib_rs);

    let mut mod_decls = String::new();
    let mut reg_calls = String::new();

    for (mod_idx, chunk) in funcs.chunks(MAX_FUNCS_PER_MODULE).enumerate() {
        let mod_name = format!("mod_{mod_idx:03}");
        let _ = writeln!(mod_decls, "mod {mod_name};");

        let mut mod_src = String::new();
        let _ = writeln!(
            mod_src,
            "#![allow(unused_variables, unused_mut, unused_assignments, unused_parens, unused_imports, unreachable_code, unreachable_patterns, dead_code, non_snake_case)]"
        );
        let _ = writeln!(mod_src);
        let _ = writeln!(mod_src, "use b3_runtime::CpuContext;");
        let _ = writeln!(mod_src, "use b3_runtime::DispatchTable;");
        let _ = writeln!(mod_src, "use b3_runtime::ExecTrap;");
        let _ = writeln!(mod_src, "use b3_runtime::GuestMemory;");
        let _ = writeln!(mod_src);

        for func in chunk {
            let code_bytes = extract_func_code(xbe, func)?;
            let lifted = lift_function_to_rust(func, code_bytes)?;
            let _ = writeln!(mod_src, "{lifted}");
            let va = func.entry_va;
            let _ = writeln!(
                reg_calls,
                "    table.register_recompiled({va:#010X}, {mod_name}::sub_{va:08X});"
            );
        }

        let mod_path = src_dir.join(format!("{mod_name}.rs"));
        write_if_changed(&mod_path, &mod_src)?;
    }

    if !mod_decls.is_empty() {
        lib_rs.push_str(&mod_decls);
        let _ = writeln!(lib_rs);
    }

    let _ = writeln!(lib_rs, "use b3_runtime::DispatchTable;");
    let _ = writeln!(lib_rs);
    let _ = writeln!(lib_rs, "/// Registers all lifted functions in this shard.");
    if reg_calls.is_empty() {
        let _ = writeln!(lib_rs, "pub fn register_shard(_table: &mut DispatchTable) {{}}");
    } else {
        let _ = writeln!(lib_rs, "pub fn register_shard(table: &mut DispatchTable) {{");
        lib_rs.push_str(&reg_calls);
        let _ = writeln!(lib_rs, "}}");
    }

    write_if_changed(&src_dir.join("lib.rs"), &lib_rs)?;

    Ok(())
}

fn emit_index_crate(out_dir: &Path, shard_names: &[String]) -> Result<(), RecompError> {
    let index_dir = out_dir.join("b3-lifted-index");
    let src_dir = index_dir.join("src");
    fs::create_dir_all(&src_dir)
        .map_err(|e| RecompError(format!("failed to create {}: {e}", src_dir.display())))?;

    let mut cargo = String::new();
    let _ = writeln!(cargo, "[package]");
    let _ = writeln!(cargo, "name = \"b3-lifted-index\"");
    let _ = writeln!(cargo, "version = \"0.1.0\"");
    let _ = writeln!(cargo, "edition = \"2024\"");
    let _ = writeln!(cargo);
    let _ = writeln!(cargo, "[dependencies]");
    let _ = writeln!(cargo, "b3-runtime = {{ workspace = true }}");
    for name in shard_names {
        let _ = writeln!(cargo, "{name} = {{ path = \"../{name}\" }}");
    }

    write_if_changed(&index_dir.join("Cargo.toml"), &cargo)?;

    let mut lib_rs = String::new();
    let _ = writeln!(
        lib_rs,
        "//! Aggregator crate registering all lifted shard crates."
    );
    let _ = writeln!(lib_rs);
    let _ = writeln!(lib_rs, "use b3_runtime::DispatchTable;");
    let _ = writeln!(lib_rs);
    let _ = writeln!(lib_rs, "/// Registers every lifted function from all shards.");
    let _ = writeln!(lib_rs, "pub fn register_all(table: &mut DispatchTable) {{");
    for name in shard_names {
        let ident = name.replace('-', "_");
        let _ = writeln!(lib_rs, "    {ident}::register_shard(table);");
    }
    let _ = writeln!(lib_rs, "}}");

    write_if_changed(&src_dir.join("lib.rs"), &lib_rs)?;

    Ok(())
}

fn emit_workspace_cargo_toml(
    out_dir: &Path,
    shard_names: &[String],
    b3_runtime_toml: &str,
) -> Result<(), RecompError> {
    let mut cargo = String::new();
    let _ = writeln!(cargo, "[workspace]");
    let _ = writeln!(cargo, "resolver = \"2\"");
    let _ = writeln!(cargo, "members = [");
    for name in shard_names {
        let _ = writeln!(cargo, "    \"{name}\",");
    }
    let _ = writeln!(cargo, "    \"b3-lifted-index\",");
    let _ = writeln!(cargo, "]");
    let _ = writeln!(cargo);
    let _ = writeln!(cargo, "[workspace.dependencies]");
    let _ = writeln!(cargo, "b3-runtime = {{ path = \"{b3_runtime_toml}\" }}");
    let _ = writeln!(cargo);
    let _ = writeln!(cargo, "# Disable DWARF debuginfo for generated lifted shards only;");
    let _ = writeln!(cargo, "# handwritten crates keep default dev debuginfo.");
    for name in shard_names {
        let _ = writeln!(cargo, "[profile.dev.package.{name}]");
        let _ = writeln!(cargo, "debug = 0");
    }
    let _ = writeln!(cargo, "[profile.dev.package.b3-lifted-index]");
    let _ = writeln!(cargo, "debug = 0");

    write_if_changed(&out_dir.join("Cargo.toml"), &cargo)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_analyze::cfg::BasicBlock;
    use b3_xbe::{RETAIL_ENTRY_XOR, RETAIL_THUNK_XOR, XBE_MAGIC};

    fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn build_xbe_with_code(text_va: u32, code: &[u8]) -> XbeImage {
        const BASE_ADDR: u32 = 0x0001_0000;
        const SIZE_OF_HEADERS: u32 = 0x1000;
        const SECTION_HEADERS_VA: u32 = BASE_ADDR + 0x0200;
        const SECTION_NAME_TEXT_VA: u32 = BASE_ADDR + 0x0280;
        const TEXT_RAW_ADDR: u32 = 0x1000;

        let raw_size = (code.len().max(0x100) as u32 + 0xFF) & !0xFF;
        let vsize = raw_size;
        let size_of_image = (text_va - BASE_ADDR) + vsize;

        let mut raw = vec![0u8; (TEXT_RAW_ADDR + raw_size) as usize];
        raw[0..4].copy_from_slice(XBE_MAGIC);
        put_u32(&mut raw, 0x104, BASE_ADDR);
        put_u32(&mut raw, 0x108, SIZE_OF_HEADERS);
        put_u32(&mut raw, 0x10C, size_of_image);
        put_u32(&mut raw, 0x11C, 1); // num_sections
        put_u32(&mut raw, 0x120, SECTION_HEADERS_VA);
        put_u32(&mut raw, 0x128, text_va ^ RETAIL_ENTRY_XOR);
        put_u32(&mut raw, 0x158, 0 ^ RETAIL_THUNK_XOR);

        let name_off = (SECTION_NAME_TEXT_VA - BASE_ADDR) as usize;
        raw[name_off..name_off + 6].copy_from_slice(b".text\0");

        let sh0 = (SECTION_HEADERS_VA - BASE_ADDR) as usize;
        put_u32(&mut raw, sh0, 0x0000_0004); // executable
        put_u32(&mut raw, sh0 + 0x04, text_va);
        put_u32(&mut raw, sh0 + 0x08, vsize);
        put_u32(&mut raw, sh0 + 0x0C, TEXT_RAW_ADDR);
        put_u32(&mut raw, sh0 + 0x10, raw_size);
        put_u32(&mut raw, sh0 + 0x14, SECTION_NAME_TEXT_VA);

        let dst = TEXT_RAW_ADDR as usize;
        raw[dst..dst + code.len()].copy_from_slice(code);

        XbeImage::parse(raw).expect("synthetic XBE should parse")
    }

    fn temp_out_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "b3_shard_gen_test_{label}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp out dir");
        dir
    }

    #[test]
    fn emits_sharded_lifted_crates_and_index_registration() {
        const TEXT_VA: u32 = 0x0010_0000;
        const FUNC_COUNT: usize = 130;
        // Each function is `mov eax, imm32; ret` (6 bytes: B8 xx xx xx xx C3).
        const FUNC_SIZE: u32 = 6;

        let mut code = Vec::with_capacity(FUNC_COUNT * FUNC_SIZE as usize);
        let mut funcs = Vec::with_capacity(FUNC_COUNT);

        for i in 0..FUNC_COUNT {
            let va = TEXT_VA + (i as u32) * FUNC_SIZE;
            code.push(0xB8);
            code.extend_from_slice(&(i as u32).to_le_bytes());
            code.push(0xC3);

            funcs.push(DiscoveredFunction {
                entry_va: va,
                end_va: va + FUNC_SIZE,
                section: ".text".to_string(),
                blocks: vec![BasicBlock {
                    start_va: va,
                    end_va: va + FUNC_SIZE,
                    successors: Vec::new(),
                }],
                direct_calls: Vec::new(),
                jump_tables: Vec::new(),
                reg_inputs_before_write: 0,
            });
        }

        // Reverse input to verify deterministic sorting by entry_va.
        funcs.reverse();

        let xbe = build_xbe_with_code(TEXT_VA, &code);
        let out_dir = temp_out_dir("index_reg");
        let shard_count = 2;

        emit_sharded_workspace(&out_dir, &xbe, &funcs, shard_count)
            .expect("emit_sharded_workspace should succeed");

        // Verify root workspace Cargo.toml.
        let root_cargo = fs::read_to_string(out_dir.join("Cargo.toml")).unwrap();
        assert!(root_cargo.contains("\"b3-lifted-00\""));
        assert!(root_cargo.contains("\"b3-lifted-01\""));
        assert!(root_cargo.contains("\"b3-lifted-index\""));
        assert!(root_cargo.contains("b3-runtime"));
        assert!(root_cargo.contains("[profile.dev.package.b3-lifted-00]\ndebug = 0"));
        assert!(root_cargo.contains("[profile.dev.package.b3-lifted-01]\ndebug = 0"));
        assert!(root_cargo.contains("[profile.dev.package.b3-lifted-index]\ndebug = 0"));

        // 130 functions across 2 shards = 65 functions per shard -> 2 submodules (64 + 1).
        for shard_name in ["b3-lifted-00", "b3-lifted-01"] {
            let shard_dir = out_dir.join(shard_name);
            assert!(shard_dir.join("Cargo.toml").is_file());
            assert!(shard_dir.join("src/mod_000.rs").is_file());
            assert!(shard_dir.join("src/mod_001.rs").is_file());
            assert!(!shard_dir.join("src/mod_002.rs").exists());

            let lib_rs = fs::read_to_string(shard_dir.join("src/lib.rs")).unwrap();
            assert!(lib_rs.contains("pub fn register_shard(table: &mut DispatchTable)"));
            assert!(lib_rs.contains("mod mod_000;"));
            assert!(lib_rs.contains("mod mod_001;"));
            assert_eq!(lib_rs.matches("table.register_recompiled(").count(), 65);
        }

        // Verify shard 00 has the first 65 functions (sorted) and shard 01 has the remaining 65.
        let shard0_lib = fs::read_to_string(out_dir.join("b3-lifted-00/src/lib.rs")).unwrap();
        assert!(shard0_lib.contains("sub_00100000"));
        assert!(shard0_lib.contains("mod_001::sub_"));

        let shard1_lib = fs::read_to_string(out_dir.join("b3-lifted-01/src/lib.rs")).unwrap();
        let last_va = TEXT_VA + ((FUNC_COUNT - 1) as u32) * FUNC_SIZE;
        assert!(shard1_lib.contains(&format!("sub_{last_va:08X}")));

        // Verify b3-lifted-index crate.
        let index_cargo = fs::read_to_string(out_dir.join("b3-lifted-index/Cargo.toml")).unwrap();
        assert!(index_cargo.contains("b3-lifted-00 = { path = \"../b3-lifted-00\" }"));
        assert!(index_cargo.contains("b3-lifted-01 = { path = \"../b3-lifted-01\" }"));

        let index_lib = fs::read_to_string(out_dir.join("b3-lifted-index/src/lib.rs")).unwrap();
        assert!(index_lib.contains("pub fn register_all(table: &mut DispatchTable)"));
        assert!(index_lib.contains("b3_lifted_00::register_shard(table);"));
        assert!(index_lib.contains("b3_lifted_01::register_shard(table);"));

        // Verify write_if_changed skips rewriting identical contents.
        let mod_path = out_dir.join("b3-lifted-00/src/mod_000.rs");
        let existing = fs::read_to_string(&mod_path).unwrap();
        assert!(!write_if_changed(&mod_path, &existing).unwrap());
        assert!(write_if_changed(&mod_path, &format!("{existing}// changed\n")).unwrap());

        let _ = fs::remove_dir_all(&out_dir);
    }
}
