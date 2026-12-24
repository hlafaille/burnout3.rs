//! `cargo xtask` dispatcher: `check-portability`, `analyze`, `codegen`, `flip-rw-module`, `next-trap`.

mod portability;

use std::env;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};
use b3_analyze::{
    AnalysisReport, DiscoveredFunction, analyze_executable_sections, build_symbol_manifest,
};
use b3_recomp::emit_sharded_workspace;
use b3_runtime::{DefaultMode, SymbolManifest, TrapReport};
use b3_xbe::XbeImage;
use b3_xiso::XisoReader;
use serde::Serialize;

const DEFAULT_SHARD_COUNT: usize = 32;
const MANIFEST_REL_PATH: &str = "generated/symbols/manifest.toml";
const SUMMARY_REL_PATH: &str = "generated/symbols/summary.json";
const LIFTED_OUT_REL_PATH: &str = "generated/lifted";
const TRAP_REPORT_REL_PATH: &str = "target/trap-reports/last_trap.json";

#[derive(Debug, Serialize)]
struct AnalysisSummary {
    sections: usize,
    kernel_imports: usize,
    functions: usize,
    rw_modules: usize,
    inline_pushbuffer_sites: usize,
    symbols: usize,
}

fn workspace_root() -> PathBuf {
    // `CARGO_MANIFEST_DIR` points to `<workspace>/xtask` when invoked via Cargo.
    if let Some(dir) = env::var_os("CARGO_MANIFEST_DIR") {
        let manifest_dir = PathBuf::from(dir);
        if let Some(parent) = manifest_dir.parent() {
            return parent.to_path_buf();
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn parse_flag_value(args: &[String], flag: &str) -> Result<Option<String>> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == flag {
            let val = args
                .get(i + 1)
                .with_context(|| format!("missing value for {flag}"))?;
            return Ok(Some(val.clone()));
        }
        if let Some(val) = args[i].strip_prefix(&format!("{flag}=")) {
            return Ok(Some(val.to_string()));
        }
        i += 1;
    }
    Ok(None)
}

fn require_flag_value(args: &[String], flag: &str) -> Result<String> {
    parse_flag_value(args, flag)?.with_context(|| format!("missing required flag {flag} <value>"))
}

fn parse_mode(mode: &str) -> Result<DefaultMode> {
    match mode {
        "trap" => Ok(DefaultMode::TrapStub),
        "oracle" => Ok(DefaultMode::OracleVerify),
        "native" => Ok(DefaultMode::NativeRust),
        "recompiled" => Ok(DefaultMode::Recompiled),
        other => bail!(
            "invalid mode `{other}` (expected: trap|oracle|native|recompiled)"
        ),
    }
}

fn run_analyze(
    root: &Path,
    iso_path: &Path,
) -> Result<(XbeImage, Vec<DiscoveredFunction>, AnalysisReport)> {
    let file = File::open(iso_path)
        .with_context(|| format!("failed to open ISO {}", iso_path.display()))?;
    let mut reader = XisoReader::open(BufReader::new(file))
        .with_context(|| format!("failed to parse XISO {}", iso_path.display()))?;

    let xbe_bytes = reader
        .read_all("default.xbe")
        .context("failed to read default.xbe from ISO")?;
    let xbe = XbeImage::parse(xbe_bytes).context("failed to parse default.xbe")?;

    let funcs = analyze_executable_sections(&xbe);
    let report = build_symbol_manifest(&xbe, &funcs);

    let symbols_dir = root.join("generated/symbols");
    fs::create_dir_all(&symbols_dir)
        .with_context(|| format!("failed to create {}", symbols_dir.display()))?;

    let manifest_path = root.join(MANIFEST_REL_PATH);
    report
        .manifest
        .save_toml(&manifest_path)
        .with_context(|| format!("failed to write {}", manifest_path.display()))?;

    let summary = AnalysisSummary {
        sections: xbe.sections().len(),
        kernel_imports: xbe.kernel_imports().len(),
        functions: funcs.len(),
        rw_modules: report.rw_modules.len(),
        inline_pushbuffer_sites: report.inline_pushbuffer_sites.len(),
        symbols: report.manifest.symbols.len(),
    };
    let summary_path = root.join(SUMMARY_REL_PATH);
    let summary_json = serde_json::to_string_pretty(&summary)
        .context("failed to serialize analysis summary")?;
    fs::write(&summary_path, summary_json)
        .with_context(|| format!("failed to write {}", summary_path.display()))?;

    println!("analyze: wrote {}", manifest_path.display());
    println!("analyze: wrote {}", summary_path.display());
    println!("  sections:                {}", summary.sections);
    println!("  kernel imports:          {}", summary.kernel_imports);
    println!("  functions:               {}", summary.functions);
    println!("  RW modules:              {}", summary.rw_modules);
    println!("  inline pushbuffer sites: {}", summary.inline_pushbuffer_sites);

    Ok((xbe, funcs, report))
}

fn flip_rw_module_in_manifest(
    manifest: &mut SymbolManifest,
    module_prefix: &str,
    mode: DefaultMode,
) -> usize {
    let mut changed = 0usize;
    for sym in &mut manifest.symbols {
        if sym.module.starts_with(module_prefix) || sym.key.starts_with(module_prefix) {
            if sym.default_mode != mode {
                sym.default_mode = mode;
                changed += 1;
            }
        }
    }
    changed
}

fn format_trap_brief(report: &TrapReport) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(out, "NEXT TRAP ACTION BRIEF");
    let _ = writeln!(out, "  symbol:    {}", report.symbol_key);
    let _ = writeln!(out, "  module:    {}", report.module);
    let _ = writeln!(out, "  target_va: {:#010x}", report.target_va);
    let _ = writeln!(out, "  caller_va: {:#010x}", report.caller_va);
    if !report.reason.is_empty() {
        let _ = writeln!(out, "  reason:    {}", report.reason);
    }
    let _ = writeln!(
        out,
        "  regs:      eax={:#010x} ecx={:#010x} edx={:#010x} esp={:#010x}",
        report.eax, report.ecx, report.edx, report.esp
    );
    if report.stack_args.is_empty() {
        let _ = writeln!(out, "  stack_args: (none)");
    } else {
        for (i, arg) in report.stack_args.iter().enumerate() {
            match report.stack_arg_strings.get(i).and_then(|s| s.as_deref()) {
                Some(s) => {
                    let _ = writeln!(out, "  arg[{i}]:    {arg:#010x} (\"{s}\")");
                }
                None => {
                    let _ = writeln!(out, "  arg[{i}]:    {arg:#010x}");
                }
            }
        }
    }
    out
}

fn run_next_trap(root: &Path, iso_path: Option<&Path>) -> Result<()> {
    let report_path = root.join(TRAP_REPORT_REL_PATH);

    if let Some(iso) = iso_path {
        let bin = root.join("target/debug/burnout3");
        let status = Command::new(&bin)
            .arg("--iso")
            .arg(iso)
            .arg("--headless")
            .arg("--stop-on-trap")
            .status()
            .with_context(|| format!("failed to run {}", bin.display()))?;
        if !report_path.is_file() {
            bail!(
                "{} exited with {status} without writing {}",
                bin.display(),
                report_path.display()
            );
        }
    }

    if !report_path.is_file() {
        bail!(
            "no trap report found at {} (pass --iso <path> to run headless capture)",
            report_path.display()
        );
    }

    let raw = fs::read_to_string(&report_path)
        .with_context(|| format!("failed to read {}", report_path.display()))?;
    let report: TrapReport = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse {}", report_path.display()))?;
    print!("{}", format_trap_brief(&report));
    Ok(())
}

fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let root = workspace_root();

    match args.first().map(String::as_str) {
        Some("check-portability") => {
            let violations = portability::check_workspace(&root)?;
            if violations.is_empty() {
                println!("check-portability: OK (no violations found)");
                Ok(())
            } else {
                for v in &violations {
                    eprintln!("{v}");
                }
                bail!("check-portability: found {} violation(s)", violations.len());
            }
        }
        Some("analyze") => {
            let iso = require_flag_value(&args[1..], "--iso")?;
            let _ = run_analyze(&root, Path::new(&iso))?;
            Ok(())
        }
        Some("codegen") => {
            let iso = require_flag_value(&args[1..], "--iso")?;
            let (xbe, funcs, _report) = run_analyze(&root, Path::new(&iso))?;
            let out_dir = root.join(LIFTED_OUT_REL_PATH);
            emit_sharded_workspace(&out_dir, &xbe, &funcs, DEFAULT_SHARD_COUNT)
                .map_err(|e| anyhow::anyhow!("codegen failed: {e}"))?;
            println!(
                "codegen: emitted {DEFAULT_SHARD_COUNT} shard crate(s) ({} function(s)) under {}",
                funcs.len(),
                out_dir.display()
            );
            Ok(())
        }
        Some("flip-rw-module") => {
            let module_prefix = args
                .get(1)
                .filter(|s| !s.starts_with("--"))
                .context("usage: flip-rw-module <module_prefix> --mode trap|oracle|native|recompiled")?;
            let mode_str = require_flag_value(&args[2..], "--mode")?;
            let mode = parse_mode(&mode_str)?;

            let manifest_path = root.join(MANIFEST_REL_PATH);
            let mut manifest = SymbolManifest::load_toml(&manifest_path)
                .with_context(|| format!("failed to load {}", manifest_path.display()))?;
            let changed = flip_rw_module_in_manifest(&mut manifest, module_prefix, mode);
            manifest
                .save_toml(&manifest_path)
                .with_context(|| format!("failed to save {}", manifest_path.display()))?;
            println!(
                "flip-rw-module: updated {changed} symbol(s) matching `{module_prefix}` to {mode:?}"
            );
            Ok(())
        }
        Some("next-trap") => {
            let iso = parse_flag_value(&args[1..], "--iso")?;
            run_next_trap(&root, iso.as_deref().map(Path::new))
        }
        Some(cmd) => bail!(
            "unknown xtask subcommand `{cmd}` (expected: check-portability, analyze, codegen, flip-rw-module, next-trap)"
        ),
        None => bail!(
            "missing xtask subcommand (expected: check-portability, analyze, codegen, flip-rw-module, next-trap)"
        ),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::{Abi, SymbolDef};

    #[test]
    fn flip_rw_module_updates_matching_symbols_only() {
        let mut manifest = SymbolManifest {
            symbols: vec![
                SymbolDef {
                    key: "rw::pipe_xbox::XboxAtomicAllInOne::node_body".into(),
                    va: 0x0010_0000,
                    size: 16,
                    module: "rw::pipe_xbox".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::TrapStub,
                },
                SymbolDef {
                    key: "rw::plcore::bamatrix::sub_00100100".into(),
                    va: 0x0010_0100,
                    size: 16,
                    module: "rw::plcore::bamatrix".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::Recompiled,
                },
            ],
        };

        let changed = flip_rw_module_in_manifest(
            &mut manifest,
            "rw::pipe_xbox",
            DefaultMode::NativeRust,
        );
        assert_eq!(changed, 1);
        assert_eq!(
            manifest.by_va(0x0010_0000).unwrap().default_mode,
            DefaultMode::NativeRust
        );
        assert_eq!(
            manifest.by_va(0x0010_0100).unwrap().default_mode,
            DefaultMode::Recompiled
        );
    }

    #[test]
    fn format_trap_brief_includes_key_fields_and_string_annotations() {
        let report = TrapReport {
            symbol_key: "xboxkrnl::DbgPrint".into(),
            module: "xboxkrnl".into(),
            target_va: 0x8001_0000,
            caller_va: 0x001D_2807,
            eax: 1,
            ecx: 2,
            edx: 3,
            esp: 0x0030_0000,
            stack_args: vec![0x0020_0000, 42],
            stack_arg_strings: vec![Some("hello".into()), None],
            reason: "unimplemented trap stub".into(),
        };

        let brief = format_trap_brief(&report);
        assert!(brief.contains("xboxkrnl::DbgPrint"));
        assert!(brief.contains("xboxkrnl"));
        assert!(brief.contains("0x80010000"));
        assert!(brief.contains("0x001d2807"));
        assert!(brief.contains("0x00200000 (\"hello\")"));
        assert!(brief.contains("0x0000002a"));
    }
}
