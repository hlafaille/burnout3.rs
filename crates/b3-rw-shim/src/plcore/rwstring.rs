//! RenderWare 3.6 `plcore` NUL-terminated string helper shims (`rwstring`).

use std::sync::Arc;

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

const MAX_RW_STR_LEN: usize = 4096;

/// Reads a NUL-terminated byte string from guest memory up to [`MAX_RW_STR_LEN`].
fn read_cstr(mem: &GuestMemory, va: u32) -> Result<Vec<u8>, MemFault> {
    let mut out = Vec::new();
    if va == 0 {
        return Ok(out);
    }
    for i in 0..MAX_RW_STR_LEN {
        let b = mem.read_u8(va.wrapping_add(i as u32))?;
        if b == 0 {
            break;
        }
        out.push(b);
    }
    Ok(out)
}

/// Computes the byte length of a NUL-terminated string in guest memory.
pub fn rwstrlen(mem: &GuestMemory, va: u32) -> Result<u32, MemFault> {
    Ok(read_cstr(mem, va)?.len() as u32)
}

/// Copies a NUL-terminated string from `src_va` to `dst_va` in guest memory.
pub fn rwstrcpy(mem: &GuestMemory, dst_va: u32, src_va: u32) -> Result<u32, MemFault> {
    if dst_va == 0 {
        return Ok(0);
    }
    let mut bytes = read_cstr(mem, src_va)?;
    bytes.push(0);
    mem.write_bytes(dst_va, &bytes)?;
    Ok(dst_va)
}

/// Performs a case-sensitive lexicographical comparison of two guest C strings.
pub fn rwstrcmp(mem: &GuestMemory, a_va: u32, b_va: u32) -> Result<i32, MemFault> {
    let a = read_cstr(mem, a_va)?;
    let b = read_cstr(mem, b_va)?;
    Ok(match a.cmp(&b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    })
}

/// Performs an ASCII case-insensitive comparison of two guest C strings.
pub fn rwstricmp(mem: &GuestMemory, a_va: u32, b_va: u32) -> Result<i32, MemFault> {
    let a = read_cstr(mem, a_va)?;
    let b = read_cstr(mem, b_va)?;
    let a_lower: Vec<u8> = a.into_iter().map(|c| c.to_ascii_lowercase()).collect();
    let b_lower: Vec<u8> = b.into_iter().map(|c| c.to_ascii_lowercase()).collect();
    Ok(match a_lower.cmp(&b_lower) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    })
}

/// Registers `rw::plcore::rwstrcpy`, `rwstrlen`, `rwstrcmp`, and `rwstricmp` into `table`.
pub fn register(table: &mut DispatchTable) {
    table.register_native_symbol(
        "rw::plcore::rwstrcpy",
        Arc::new(|ctx, mem, _table| {
            let dst_va = read_stack_arg(ctx, mem, 0)?;
            let src_va = read_stack_arg(ctx, mem, 1)?;
            let res = rwstrcpy(mem, dst_va, src_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, res)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::rwstrlen",
        Arc::new(|ctx, mem, _table| {
            let s_va = read_stack_arg(ctx, mem, 0)?;
            let len = rwstrlen(mem, s_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, len)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::rwstrcmp",
        Arc::new(|ctx, mem, _table| {
            let a_va = read_stack_arg(ctx, mem, 0)?;
            let b_va = read_stack_arg(ctx, mem, 1)?;
            let cmp = rwstrcmp(mem, a_va, b_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, cmp as u32)?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::plcore::rwstricmp",
        Arc::new(|ctx, mem, _table| {
            let a_va = read_stack_arg(ctx, mem, 0)?;
            let b_va = read_stack_arg(ctx, mem, 1)?;
            let cmp = rwstricmp(mem, a_va, b_va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, cmp as u32)?;
            Ok(())
        }),
    );
}
