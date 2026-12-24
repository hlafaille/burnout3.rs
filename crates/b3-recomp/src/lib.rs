//! `b3-recomp` — x86 to Rust static recompiler backend.

use std::fmt;

pub mod fpu_sse;
pub mod lifter;

pub use lifter::lift_function_to_rust;

/// Error returned when static lifting cannot proceed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecompError(pub String);

impl fmt::Display for RecompError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RecompError {}
