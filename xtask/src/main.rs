//! `cargo xtask` dispatcher: `check-portability` (and future pipeline subcommands).

mod portability;

use anyhow::{bail, Result};
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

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

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("check-portability") => {
            let root = workspace_root();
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
        Some(cmd) => bail!("unknown xtask subcommand `{cmd}` (expected: check-portability)"),
        None => bail!("missing xtask subcommand (expected: check-portability)"),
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
