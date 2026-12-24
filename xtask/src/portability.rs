//! Portability and clean-room source scanner for `cargo xtask check-portability`.

use anyhow::{Context, Result};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// A single forbidden pattern match discovered in a scanned file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortabilityViolation {
    pub path: PathBuf,
    pub line: usize,
    pub rule: &'static str,
    pub excerpt: String,
}

impl fmt::Display for PortabilityViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: [{}] {}",
            self.path.display(),
            self.line,
            self.rule,
            self.excerpt.trim()
        )
    }
}

struct Rule {
    name: &'static str,
    pattern: &'static str,
    case_insensitive: bool,
}

const FORBIDDEN_RULES: &[Rule] = &[
    Rule {
        name: "os-cfg-target-os",
        pattern: "target_os",
        case_insensitive: false,
    },
    Rule {
        name: "os-cfg-target-family",
        pattern: "target_family",
        case_insensitive: false,
    },
    Rule {
        name: "os-api-libc-mmap",
        pattern: "libc::mmap",
        case_insensitive: false,
    },
    Rule {
        name: "banned-crate-objc2",
        pattern: "objc2",
        case_insensitive: false,
    },
    Rule {
        name: "banned-crate-winapi",
        pattern: "winapi",
        case_insensitive: false,
    },
    Rule {
        name: "banned-crate-core-audio",
        pattern: "core-audio",
        case_insensitive: false,
    },
    Rule {
        name: "banned-crate-alsa",
        pattern: "alsa",
        case_insensitive: false,
    },
    Rule {
        name: "proprietary-ea-confidential",
        pattern: "EA Confidential",
        case_insensitive: true,
    },
    Rule {
        name: "proprietary-confidential",
        pattern: "Proprietary and confidential",
        case_insensitive: true,
    },
    Rule {
        name: "proprietary-rw-sdk",
        pattern: "RenderWare(TM) Graphics SDK",
        case_insensitive: true,
    },
];

/// Scan a single file's text contents for portability or proprietary-SDK violations.
pub fn scan_source_text(path: &Path, content: &str) -> Vec<PortabilityViolation> {
    let mut violations = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let line_lower = line.to_ascii_lowercase();
        for rule in FORBIDDEN_RULES {
            let matched = if rule.case_insensitive {
                line_lower.contains(&rule.pattern.to_ascii_lowercase())
            } else {
                line.contains(rule.pattern)
            };
            if matched {
                violations.push(PortabilityViolation {
                    path: path.to_path_buf(),
                    line: idx + 1,
                    rule: rule.name,
                    excerpt: line.to_string(),
                });
            }
        }
    }
    violations
}

/// Walk `crates/`, `bins/`, and `xtask/src/` under `root` and scan all `.rs` and `Cargo.toml` files.
pub fn check_workspace(root: &Path) -> Result<Vec<PortabilityViolation>> {
    let mut violations = Vec::new();
    let scan_roots = [
        root.join("crates"),
        root.join("bins"),
        root.join("xtask").join("src"),
    ];
    let self_file = root.join("xtask").join("src").join("portability.rs");

    for scan_root in &scan_roots {
        if !scan_root.exists() {
            continue;
        }
        walk_dir(scan_root, root, &self_file, &mut violations)?;
    }

    Ok(violations)
}

fn walk_dir(
    dir: &Path,
    root: &Path,
    self_file: &Path,
    violations: &mut Vec<PortabilityViolation>,
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .with_context(|| format!("failed to read directory {}", dir.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("failed to iterate directory {}", dir.display()))?;
    entries.sort_by_key(|e| e.path());

    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            walk_dir(&path, root, self_file, violations)?;
            continue;
        }
        if path == self_file {
            continue;
        }
        let should_scan = path.extension().and_then(|s| s.to_str()) == Some("rs")
            || path.file_name().and_then(|s| s.to_str()) == Some("Cargo.toml");
        if !should_scan {
            continue;
        }
        let content = fs::read_to_string(&path)
            .with_context(|| format!("failed to read file {}", path.display()))?;
        let display_path = path.strip_prefix(root).unwrap_or(&path);
        violations.extend(scan_source_text(display_path, &content));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_target_os_cfg_and_proprietary_markers() {
        let bad = "#[cfg(target_os = \"macos\")]\nfn foo() {}\n// EA Confidential\n";
        let violations = scan_source_text(std::path::Path::new("crates/foo/src/lib.rs"), bad);
        assert_eq!(violations.len(), 2);
        let clean = "pub fn portable_add(a: u32, b: u32) -> u32 { a + b }\n";
        assert!(scan_source_text(std::path::Path::new("crates/foo/src/lib.rs"), clean).is_empty());
    }
}
