//! `b3-oracle` — differential guest-RAM snapshot oracle comparing recompiled
//! guest execution against native Rust shims.

pub mod diff;
pub mod snapshot;

pub use diff::{
    MemWordDiff, OracleDiff, OracleTolerance, compare_snapshots, run_differential_oracle,
};
pub use snapshot::{MemorySnapshot, RangeSnapshot};
