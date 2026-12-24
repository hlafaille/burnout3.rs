//! x86 calling convention adapters for reading arguments, pushing calls, and returning.

use crate::cpu::CpuContext;
use crate::memory::{GuestMemory, MemFault};
use crate::symbols::Abi;

/// Reads stack argument `index` (0-based) from `[esp + 4 + index * 4]`.
#[inline]
pub fn read_stack_arg(ctx: &CpuContext, mem: &GuestMemory, index: usize) -> Result<u32, MemFault> {
    let offset = 4u32.wrapping_add((index as u32).wrapping_mul(4));
    mem.read_u32(ctx.esp.wrapping_add(offset))
}

/// Reads the return address at the top of the guest stack (`[esp]`).
#[inline]
pub fn read_ret_addr(ctx: &CpuContext, mem: &GuestMemory) -> Result<u32, MemFault> {
    mem.read_u32(ctx.esp)
}

/// Returns from a guest call according to `abi`.
///
/// Sets `eax = retval`, pops the return virtual address into `eip`, and adds
/// `stack_bytes` to `esp` for callee-cleanup ABIs (`Stdcall`, `Thiscall`,
/// `Fastcall`, `CustomRegs`). `Cdecl` adds `0` extra bytes.
pub fn return_with_abi(
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    abi: Abi,
    retval: u32,
) -> Result<(), MemFault> {
    let ret_va = read_ret_addr(ctx, mem)?;
    let extra = match abi {
        Abi::Cdecl => 0,
        Abi::Stdcall { stack_bytes }
        | Abi::Thiscall { stack_bytes }
        | Abi::Fastcall { stack_bytes }
        | Abi::CustomRegs { stack_bytes, .. } => u32::from(stack_bytes),
    };
    ctx.eax = retval;
    ctx.eip = ret_va;
    ctx.esp = ctx.esp.wrapping_add(4).wrapping_add(extra);
    Ok(())
}

/// Places `args` into guest registers and stack according to `abi`.
///
/// Stack arguments are pushed right-to-left:
/// - `Cdecl`, `Stdcall`, `CustomRegs`: all `args` pushed right-to-left.
/// - `Thiscall`: `args[0]` in `ecx`, remaining pushed right-to-left.
/// - `Fastcall`: `args[0]` in `ecx`, `args[1]` in `edx`, remaining pushed right-to-left.
///
/// On memory fault, `esp` is restored to its value prior to this call.
pub fn push_args_for_abi(
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    abi: Abi,
    args: &[u32],
) -> Result<(), MemFault> {
    let saved_esp = ctx.esp;
    let saved_ecx = ctx.ecx;
    let saved_edx = ctx.edx;

    let stack_args = match abi {
        Abi::Cdecl | Abi::Stdcall { .. } | Abi::CustomRegs { .. } => args,
        Abi::Thiscall { .. } => {
            if let Some((&first, rest)) = args.split_first() {
                ctx.ecx = first;
                rest
            } else {
                &[]
            }
        }
        Abi::Fastcall { .. } => {
            if let Some(&first) = args.first() {
                ctx.ecx = first;
            }
            if let Some(&second) = args.get(1) {
                ctx.edx = second;
                &args[2..]
            } else {
                &[]
            }
        }
    };

    for &arg in stack_args.iter().rev() {
        if let Err(err) = ctx.push32(mem, arg) {
            ctx.esp = saved_esp;
            ctx.ecx = saved_ecx;
            ctx.edx = saved_edx;
            return Err(err);
        }
    }

    Ok(())
}
