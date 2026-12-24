//! `b3-analyze` — x86 binary analysis, CFG recovery, and function boundary discovery.

pub mod cfg;
pub mod jumptable;

pub use cfg::{BasicBlock, DiscoveredFunction, JumpTable, analyze_executable_sections};
