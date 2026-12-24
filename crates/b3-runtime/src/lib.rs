//! `b3-runtime` — guest memory arena and runtime support primitives.

pub mod cpu;
pub mod memory;

pub use cpu::{CpuContext, FpuState};
pub use memory::{GUEST_SPACE_SIZE, GuestMemory, GuestPtr, MemFault, PAGE_SIZE, PagePerm};
