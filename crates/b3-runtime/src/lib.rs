//! `b3-runtime` — guest memory arena and runtime support primitives.

pub mod memory;

pub use memory::{GUEST_SPACE_SIZE, GuestMemory, GuestPtr, MemFault, PAGE_SIZE, PagePerm};
