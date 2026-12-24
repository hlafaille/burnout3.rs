//! Burnout 3: Takedown host runner binary.

use std::fs::File;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use b3_runtime::{ExecTrap, SymbolManifest};
use b3_xbe::XbeImage;
use b3_xiso::{VirtualFileSystem, XisoReader};

use burnout3::boot::{BootConfig, DEFAULT_TRAP_REPORT_PATH, run_xbe_image};

struct CliArgs {
    iso_path: PathBuf,
    manifest_path: Option<PathBuf>,
    headless: bool,
    max_steps: Option<u64>,
    stop_on_trap: bool,
    trace_shims: bool,
    trap_report_path: PathBuf,
}

fn print_usage() {
    eprintln!(
        "Usage: burnout3 --iso <path> [--manifest <path>] [--headless] [--max-steps <N>] [--stop-on-trap] [--trace-shims] [--trap-report <path>]"
    );
}

fn parse_args() -> Result<CliArgs> {
    let mut iso_path: Option<PathBuf> = None;
    let mut manifest_path: Option<PathBuf> = None;
    let mut headless = false;
    let mut max_steps: Option<u64> = None;
    let mut stop_on_trap = false;
    let mut trace_shims = false;
    let mut trap_report_path = PathBuf::from(DEFAULT_TRAP_REPORT_PATH);

    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--iso" => {
                let value = args.next().context("missing value for --iso")?;
                iso_path = Some(PathBuf::from(value));
            }
            "--manifest" => {
                let value = args.next().context("missing value for --manifest")?;
                manifest_path = Some(PathBuf::from(value));
            }
            "--headless" => {
                headless = true;
            }
            "--max-steps" => {
                let value = args.next().context("missing value for --max-steps")?;
                let parsed: u64 = value
                    .parse()
                    .with_context(|| format!("invalid --max-steps value: {value}"))?;
                max_steps = Some(parsed);
            }
            "--stop-on-trap" => {
                stop_on_trap = true;
            }
            "--trace-shims" => {
                trace_shims = true;
            }
            "--trap-report" => {
                let value = args.next().context("missing value for --trap-report")?;
                trap_report_path = PathBuf::from(value);
            }
            "--help" | "-h" => {
                print_usage();
                std::process::exit(0);
            }
            other => {
                print_usage();
                bail!("unknown argument: {other}");
            }
        }
    }

    let iso_path = iso_path.context("missing required flag --iso <path>")?;

    Ok(CliArgs {
        iso_path,
        manifest_path,
        headless,
        max_steps,
        stop_on_trap,
        trace_shims,
        trap_report_path,
    })
}

fn run() -> Result<ExitCode> {
    let args = parse_args()?;

    let iso_file = File::open(&args.iso_path)
        .with_context(|| format!("failed to open ISO {}", args.iso_path.display()))?;
    let mut reader = XisoReader::open(iso_file)
        .with_context(|| format!("failed to parse XISO {}", args.iso_path.display()))?;
    let xbe_bytes = reader
        .read_all(r"D:\default.xbe")
        .context("failed to read default.xbe from ISO")?;
    let xbe = XbeImage::parse(xbe_bytes).context("failed to parse default.xbe")?;

    let mut vfs = VirtualFileSystem::new();
    vfs.mount_d_iso(&args.iso_path)
        .with_context(|| format!("failed to mount ISO into VFS: {}", args.iso_path.display()))?;
    let t_dir = PathBuf::from("target/xbox-fs/T");
    let u_dir = PathBuf::from("target/xbox-fs/U");
    let z_dir = PathBuf::from("target/xbox-fs/Z");
    let _ = std::fs::create_dir_all(&t_dir);
    let _ = std::fs::create_dir_all(&u_dir);
    let _ = std::fs::create_dir_all(&z_dir);
    let _ = vfs.mount_t_dir(&t_dir);
    let _ = vfs.mount_u_dir(&u_dir);
    let _ = vfs.mount_z_dir(&z_dir);
    let vfs = Arc::new(vfs);

    let manifest = match &args.manifest_path {
        Some(path) => Some(
            SymbolManifest::load_toml(path)
                .with_context(|| format!("failed to load symbol manifest {}", path.display()))?,
        ),
        None => None,
    };

    let cfg = BootConfig {
        iso_path: Some(args.iso_path),
        headless: args.headless,
        max_steps: args.max_steps,
        stop_on_trap: args.stop_on_trap,
        trace_shims: args.trace_shims,
        trap_report_path: args.trap_report_path,
    };

    match run_xbe_image(&xbe, vfs, manifest.as_ref(), &cfg, |_dispatch| {}) {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(ExecTrap::UnimplementedShim(report)) => {
            eprintln!("{}", report.format_human());
            Ok(ExitCode::SUCCESS)
        }
        Err(trap) => {
            eprintln!("burnout3: execution trapped: {trap}");
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("burnout3: error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
