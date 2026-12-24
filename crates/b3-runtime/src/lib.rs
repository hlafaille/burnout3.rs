//! `b3-runtime` — guest memory arena and runtime support primitives.

pub mod abi;
pub mod cpu;
pub mod dispatch;
pub mod memory;
pub mod symbols;
pub mod trap;

pub use abi::{push_args_for_abi, read_ret_addr, read_stack_arg, return_with_abi};
pub use cpu::{CpuContext, FpuState};
pub use dispatch::{
    DispatchTable, GuestFn, NativeShimFn, SENTINEL_RETURN_VA, SYNTHETIC_THUNK_BASE,
};
pub use memory::{GUEST_SPACE_SIZE, GuestMemory, GuestPtr, MemFault, PAGE_SIZE, PagePerm};
pub use symbols::{Abi, DefaultMode, SymbolDef, SymbolManifest};
pub use trap::{ExecTrap, TrapReport};
