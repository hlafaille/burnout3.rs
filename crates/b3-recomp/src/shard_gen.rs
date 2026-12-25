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

const HOT_CRATE: &str = "b3-lifted-hot";

/// Retail Race samples spend most of the lifted CPU time in these loops.
/// Keep cold code in its original shard and module so other edits stay cheap.
/// This only changes the compiler profile. All dispatch entries are lifted.
fn frequent_in_race(va: u32) -> bool {
    matches!(va,
        // Scene submission, material state and RenderWare draw helpers.
        0x0003_8C60..=0x0003_B2B0 |
        0x001A_D510..=0x001B_2940 |
        0x001C_7710..=0x001C_7960 |
        0x001D_7040..=0x001D_7D70 |
        0x001D_ABA0..=0x001D_ABD0 |
        // The per-frame decoder reached from 0x001CEB10 via 0x003019D6.
        0x0030_0E7B..=0x0030_C891
    )
}

/// The sampled game loop is spread across several shards. Use representative
/// entry points so discovery changes cannot silently select a different shard.
/// Level 2 lets rustc specialize guest memory checks on the render path.
fn gameplay_optimization(functions: &[&DiscoveredFunction]) -> u8 {
    // Keep the shard containing this function at level 1. With level 2
    // we observed a compiler crash in recursive loop exit analysis.
    let has = |addr| functions.iter().any(|f| f.entry_va == addr);
    if has(0x0011_0AD0) {
        1
    } else if [0x0001_1640, 0x0003_67C0, 0x0016_F400, 0x001C_7430]
        .into_iter()
        .any(has)
    {
        2
    } else if [0x001F_B0A0, 0x0020_D130, 0x0024_4DF0].into_iter().any(has) {
        1
    } else {
        0
    }
}

/// Inclusive virtual-address range of the retail XDK 1.0.5849 XMV/WMV2 decoder
/// extracted into its own `opt-level = 3` crate (`b3-lifted-xmv`).
pub const XMV_VA_START: u32 = 0x002C_BF30;
pub const XMV_VA_END: u32 = 0x002D_3B3C;

/// `XMVDecoder_GetNextFrame` VA inside `b3-lifted-xmv`.
const XMV_GET_NEXT_FRAME_VA: u32 = 0x002C_CB1C;

/// `ConvertYUVToSurface` VA inside `b3-lifted-xmv`.
const XMV_CONVERT_YUV_VA: u32 = 0x002C_DC6D;

/// Emits a standalone Cargo workspace under `out_dir` containing `shard_count`
/// lifted crates (`b3-lifted-00`, `b3-lifted-01`, ..., hex formatted), an
/// aggregator crate `b3-lifted-index` exposing `register_all(&mut DispatchTable)`,
/// an optional optimized `b3-lifted-hot` crate, the XMV decoder crate `b3-lifted-xmv`, and a thin runner
/// crate `b3-lifted-runner` delegating to `burnout3::lifted_shims::run_lifted_cli`.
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

    let b3_runtime_toml = workspace_crate_toml_path(out_dir, "crates/b3-runtime");
    let burnout3_toml =
        workspace_crate_toml_path(&out_dir.join("b3-lifted-runner"), "bins/burnout3");

    let total = sorted.len();
    let base = total / shard_count;
    let rem = total % shard_count;

    let mut shard_names = Vec::with_capacity(shard_count + 1);
    let mut opt_levels = Vec::with_capacity(shard_count + 1);
    let mut cursor = 0usize;

    for shard_idx in 0..shard_count {
        let count = base + usize::from(shard_idx < rem);
        let shard_funcs = &sorted[cursor..cursor + count];
        cursor += count;

        let crate_name = format!("b3-lifted-{shard_idx:02x}");
        opt_levels.push(gameplay_optimization(shard_funcs));
        emit_shard_crate(out_dir, &crate_name, xbe, shard_funcs)?;
        shard_names.push(crate_name);
    }

    let hot: Vec<_> = sorted
        .iter()
        .copied()
        .filter(|f| frequent_in_race(f.entry_va))
        .collect();
    if !hot.is_empty() {
        emit_shard_crate(out_dir, HOT_CRATE, xbe, &hot)?;
        shard_names.push(HOT_CRATE.to_owned());
        opt_levels.push(3);
    }

    let xmv_funcs: Vec<&DiscoveredFunction> = sorted
        .iter()
        .copied()
        .filter(|f| (XMV_VA_START..=XMV_VA_END).contains(&f.entry_va))
        .collect();
    let (xmv_get_next_frame, xmv_convert_yuv) = emit_xmv_crate(out_dir, xbe, &xmv_funcs)?;

    emit_index_crate(out_dir, &shard_names)?;
    emit_runner_crate(
        out_dir,
        &burnout3_toml,
        xmv_get_next_frame.as_deref(),
        xmv_convert_yuv.as_deref(),
    )?;
    emit_workspace_cargo_toml(out_dir, &shard_names, &opt_levels, &b3_runtime_toml)?;

    Ok(())
}

fn resolve_workspace_root() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(crates_dir) = manifest_dir.parent()
        && let Some(root) = crates_dir.parent()
    {
        return root.to_path_buf();
    }
    PathBuf::from(".")
}

fn workspace_crate_toml_path(out_dir: &Path, rel_from_root: &str) -> String {
    let root = resolve_workspace_root();
    if let Ok(rel_out) = out_dir.strip_prefix(&root) {
        let depth = rel_out.components().count();
        if depth > 0 {
            let mut prefix = String::new();
            for _ in 0..depth {
                prefix.push_str("../");
            }
            return format!("{prefix}{rel_from_root}");
        }
    }
    format_toml_path(&root.join(rel_from_root))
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
            if crate_name != HOT_CRATE && frequent_in_race(func.entry_va) {
                continue;
            }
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

fn emit_xmv_crate(
    out_dir: &Path,
    xbe: &XbeImage,
    funcs: &[&DiscoveredFunction],
) -> Result<(Option<String>, Option<String>), RecompError> {
    let xmv_dir = out_dir.join("b3-lifted-xmv");
    let src_dir = xmv_dir.join("src");
    fs::create_dir_all(&src_dir)
        .map_err(|e| RecompError(format!("failed to create {}: {e}", src_dir.display())))?;

    let mut cargo = String::new();
    let _ = writeln!(cargo, "[package]");
    let _ = writeln!(cargo, "name = \"b3-lifted-xmv\"");
    let _ = writeln!(cargo, "version = \"0.1.0\"");
    let _ = writeln!(cargo, "edition = \"2024\"");
    let _ = writeln!(cargo);
    let _ = writeln!(cargo, "[dependencies]");
    let _ = writeln!(cargo, "b3-runtime = {{ workspace = true }}");
    write_if_changed(&xmv_dir.join("Cargo.toml"), &cargo)?;

    let mut lib_rs = String::new();
    let _ = writeln!(
        lib_rs,
        "//! Auto-generated `opt-level = 3` lifted XMV/WMV2 decoder crate."
    );
    let _ = writeln!(lib_rs);

    let mut mod_decls = String::new();
    let mut reg_calls = String::new();
    let mut get_next_frame_path = None;
    let mut convert_yuv_path = None;

    for (mod_idx, chunk) in funcs.chunks(MAX_FUNCS_PER_MODULE).enumerate() {
        let mod_name = format!("mod_{mod_idx:03}");
        let _ = writeln!(mod_decls, "pub mod {mod_name};");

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
            let fn_path = format!("{mod_name}::sub_{va:08X}");
            let _ = writeln!(reg_calls, "    table.register_recompiled({va:#010X}, {fn_path});");
            if va == XMV_GET_NEXT_FRAME_VA {
                get_next_frame_path = Some(format!("b3_lifted_xmv::{fn_path}"));
            } else if va == XMV_CONVERT_YUV_VA {
                convert_yuv_path = Some(format!("b3_lifted_xmv::{fn_path}"));
            }
        }

        write_if_changed(&src_dir.join(format!("{mod_name}.rs")), &mod_src)?;
    }

    if !mod_decls.is_empty() {
        lib_rs.push_str(&mod_decls);
        let _ = writeln!(lib_rs);
    }

    let _ = writeln!(lib_rs, "use b3_runtime::DispatchTable;");
    let _ = writeln!(lib_rs);
    let _ = writeln!(
        lib_rs,
        "/// Registers all lifted XMV/WMV2 decoder functions."
    );
    if reg_calls.is_empty() {
        let _ = writeln!(lib_rs, "pub fn register_xmv(_table: &mut DispatchTable) {{}}");
    } else {
        let _ = writeln!(lib_rs, "pub fn register_xmv(table: &mut DispatchTable) {{");
        lib_rs.push_str(&reg_calls);
        let _ = writeln!(lib_rs, "}}");
    }

    write_if_changed(&src_dir.join("lib.rs"), &lib_rs)?;

    Ok((get_next_frame_path, convert_yuv_path))
}

fn emit_runner_crate(
    out_dir: &Path,
    burnout3_toml: &str,
    xmv_get_next_frame: Option<&str>,
    xmv_convert_yuv: Option<&str>,
) -> Result<(), RecompError> {
    let runner_dir = out_dir.join("b3-lifted-runner");
    let src_dir = runner_dir.join("src");
    fs::create_dir_all(&src_dir)
        .map_err(|e| RecompError(format!("failed to create {}: {e}", src_dir.display())))?;

    let mut cargo = String::new();
    let _ = writeln!(cargo, "[package]");
    let _ = writeln!(cargo, "name = \"b3-lifted-runner\"");
    let _ = writeln!(cargo, "version = \"0.1.0\"");
    let _ = writeln!(cargo, "edition = \"2024\"");
    let _ = writeln!(cargo);
    let _ = writeln!(cargo, "[dependencies]");
    let _ = writeln!(cargo, "b3-lifted-index = {{ path = \"../b3-lifted-index\" }}");
    let _ = writeln!(cargo, "b3-lifted-xmv = {{ path = \"../b3-lifted-xmv\" }}");
    let _ = writeln!(cargo, "burnout3 = {{ path = \"{burnout3_toml}\" }}");
    write_if_changed(&runner_dir.join("Cargo.toml"), &cargo)?;

    let gnf_expr = xmv_get_next_frame
        .map(|p| format!("Some({p})"))
        .unwrap_or_else(|| "None".to_string());
    let yuv_expr = xmv_convert_yuv
        .map(|p| format!("Some({p})"))
        .unwrap_or_else(|| "None".to_string());

    let mut main_rs = String::new();
    let _ = writeln!(
        main_rs,
        "//! Auto-generated thin runner binary. Do not add bringup shims here;"
    );
    let _ = writeln!(
        main_rs,
        "//! edit `bins/burnout3/src/lifted_shims.rs` or `crates/` instead."
    );
    let _ = writeln!(main_rs);
    let _ = writeln!(main_rs, "use std::process::ExitCode;");
    let _ = writeln!(main_rs);
    let _ = writeln!(
        main_rs,
        "use burnout3::lifted_shims::{{LiftedEntrypoints, run_lifted_cli}};"
    );
    let _ = writeln!(main_rs);
    let _ = writeln!(main_rs, "fn main() -> ExitCode {{");
    let _ = writeln!(main_rs, "    run_lifted_cli(LiftedEntrypoints {{");
    let _ = writeln!(
        main_rs,
        "        register_all: b3_lifted_index::register_all,"
    );
    let _ = writeln!(
        main_rs,
        "        register_xmv: b3_lifted_xmv::register_xmv,"
    );
    let _ = writeln!(main_rs, "        xmv_get_next_frame: {gnf_expr},");
    let _ = writeln!(main_rs, "        xmv_convert_yuv_fallback: {yuv_expr},");
    let _ = writeln!(main_rs, "    }})");
    let _ = writeln!(main_rs, "}}");
    write_if_changed(&src_dir.join("main.rs"), &main_rs)?;

    Ok(())
}

fn emit_workspace_cargo_toml(
    out_dir: &Path,
    shard_names: &[String],
    opt_levels: &[u8],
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
    let _ = writeln!(cargo, "    \"b3-lifted-xmv\",");
    let _ = writeln!(cargo, "    \"b3-lifted-runner\",");
    let _ = writeln!(cargo, "]");
    let _ = writeln!(cargo);
    let _ = writeln!(cargo, "[workspace.dependencies]");
    let _ = writeln!(cargo, "b3-runtime = {{ path = \"{b3_runtime_toml}\" }}");
    let _ = writeln!(cargo);
    let _ = writeln!(
        cargo,
        "# Keep debug symbols for bringup overrides and device code."
    );
    for (name, &level) in shard_names.iter().zip(opt_levels) {
        let _ = writeln!(cargo, "[profile.dev.package.{name}]");
        let _ = writeln!(cargo, "debug = 0");
        if level > 0 {
            let _ = writeln!(cargo, "opt-level = {level}");
        }
        if name == "b3-lifted-1d" || level > 0 {
            let _ = writeln!(cargo, "debug-assertions = false");
            let _ = writeln!(cargo, "overflow-checks = false");
        }
    }
    let _ = writeln!(cargo, "[profile.dev.package.b3-lifted-index]");
    let _ = writeln!(cargo, "debug = 0");
    for (name, level, strip_debug) in [
        ("b3-lifted-xmv", 3, true),
        ("b3-gpu-bridge", 3, true),
        ("b3-lifted-runner", 2, false),
        ("b3-runtime", 3, false),
        ("burnout3", 2, false),
        ("b3-xbox-d3d8", 3, false),
        ("b3-platform-sdl3", 3, false),
        ("naga", 2, false),
        ("b3-xbox-dsound", 3, false),
        ("b3-rw-shim", 3, false),
    ] {
        let _ = writeln!(cargo, "[profile.dev.package.{name}]");
        if strip_debug {
            let _ = writeln!(cargo, "debug = 0");
        }
        let _ = writeln!(cargo, "opt-level = {level}");
        let _ = writeln!(cargo, "debug-assertions = false");
        let _ = writeln!(cargo, "overflow-checks = false");
    }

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
    fn optimized_functions_are_registered_once_without_moving_their_neighbors() {
        let busy = 0x001c_7430;
        let entry = 0x001c_7710;
        let xbe = build_xbe_with_code(busy, &vec![0xc3; (entry - busy + 1) as usize]);
        let functions = [busy, entry - 1, entry].map(|va| DiscoveredFunction {
            entry_va: va,
            end_va: va + 1,
            section: ".text".into(),
            blocks: vec![BasicBlock {
                start_va: va,
                end_va: va + 1,
                successors: vec![],
            }],
            direct_calls: vec![],
            jump_tables: vec![],
            reg_inputs_before_write: 0,
        });
        let mut large = functions[0].clone();
        large.entry_va = 0x0011_0ad0;
        assert_eq!(gameplay_optimization(&[&large, &functions[0]]), 1);
        let dir = temp_out_dir("hot");
        emit_sharded_workspace(&dir, &xbe, &functions, 2).unwrap();
        let registered =
            |name: &str| fs::read_to_string(dir.join(name).join("src/lib.rs")).unwrap();
        assert!(registered("b3-lifted-00").contains("sub_001C770F"));
        assert!(!registered("b3-lifted-01").contains("sub_001C7710"));
        assert_eq!(registered(HOT_CRATE).matches("sub_001C7710").count(), 1);
        assert_eq!(
            registered("b3-lifted-index")
                .matches("b3_lifted_hot::register_shard")
                .count(),
            1
        );
        let cargo = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        assert!(cargo.contains("[profile.dev.package.b3-lifted-00]\ndebug = 0\nopt-level = 2"));
        assert!(!cargo.contains("[profile.dev.package.b3-lifted-01]\ndebug = 0\nopt-level"));
        assert!(cargo.contains("[profile.dev.package.b3-lifted-hot]\ndebug = 0\nopt-level = 3"));
        assert!(cargo.contains("[profile.dev.package.naga]\nopt-level = 2"));
        for krate in ["b3-xbox-d3d8", "b3-platform-sdl3", "b3-runtime"] {
            assert!(cargo.contains(&format!("[profile.dev.package.{krate}]\nopt-level = 3")));
        }
        let _ = fs::remove_dir_all(dir);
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
        assert!(root_cargo.contains("\"b3-lifted-xmv\""));
        assert!(root_cargo.contains("\"b3-lifted-runner\""));
        assert!(root_cargo.contains("b3-runtime"));
        assert!(root_cargo.contains("[profile.dev.package.b3-lifted-00]\ndebug = 0"));
        assert!(root_cargo.contains("[profile.dev.package.b3-lifted-01]\ndebug = 0"));
        assert!(root_cargo.contains("[profile.dev.package.b3-lifted-index]\ndebug = 0"));
        assert!(root_cargo.contains("[profile.dev.package.b3-lifted-xmv]\ndebug = 0\nopt-level = 3"));
        assert!(root_cargo.contains("[profile.dev.package.b3-lifted-runner]\nopt-level = 2"));

        assert!(out_dir.join("b3-lifted-xmv/Cargo.toml").is_file());
        let xmv_lib = fs::read_to_string(out_dir.join("b3-lifted-xmv/src/lib.rs")).unwrap();
        assert!(xmv_lib.contains("pub fn register_xmv("));

        let runner_cargo = fs::read_to_string(out_dir.join("b3-lifted-runner/Cargo.toml")).unwrap();
        assert!(runner_cargo.contains("burnout3 = { path = "));
        assert!(runner_cargo.contains("b3-lifted-index = { path = \"../b3-lifted-index\" }"));
        assert!(runner_cargo.contains("b3-lifted-xmv = { path = \"../b3-lifted-xmv\" }"));
        let runner_main = fs::read_to_string(out_dir.join("b3-lifted-runner/src/main.rs")).unwrap();
        assert!(runner_main.contains("run_lifted_cli(LiftedEntrypoints"));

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
