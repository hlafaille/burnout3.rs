//! Xbox D3D8 guest resource creation, ref-counting, and lock/unlock shims.

use std::sync::Arc;

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, PagePerm, read_stack_arg, return_with_abi};

use crate::{D3d8Context, D3d8HleState, D3dResourceInfo};

/// Size of the guest-visible `D3DResource` header (`Common`, `Data`, `Lock`, `Format`, `Size`).
pub const D3D_RESOURCE_HEADER_SIZE: usize = 20;

const S_OK: u32 = 0;

/// Allocates a region of `size` bytes aligned to `align` from the D3D8 guest heap and maps it RW.
pub(crate) fn alloc_guest_region(
    state: &mut D3d8HleState,
    mem: &GuestMemory,
    size: usize,
    align: u32,
) -> u32 {
    let align_mask = align.max(1) - 1;
    let va = (state.next_alloc_va.wrapping_add(align_mask)) & !align_mask;
    let alloc_len = size.max(16);
    mem.set_permissions(va, alloc_len, PagePerm::READ | PagePerm::WRITE);
    state.next_alloc_va = va.wrapping_add(alloc_len as u32);
    va
}

/// Writes a 20-byte Xbox `D3DResource` header into guest memory.
pub(crate) fn write_d3d_resource_header(
    mem: &GuestMemory,
    va: u32,
    common: u32,
    data_va: u32,
    lock: u32,
    format: u32,
    size: u32,
) -> Result<(), MemFault> {
    mem.write_u32(va, common)?;
    mem.write_u32(va.wrapping_add(4), data_va)?;
    mem.write_u32(va.wrapping_add(8), lock)?;
    mem.write_u32(va.wrapping_add(12), format)?;
    mem.write_u32(va.wrapping_add(16), size)?;
    Ok(())
}

/// Returns the approximate bytes per pixel for common Xbox D3D8 uncompressed formats.
pub(crate) fn bytes_per_pixel(format: u32) -> u32 {
    match format {
        // 8-bit formats (P8, A8, L8, etc.)
        0x0B | 0x00 | 0x13 | 0x19 => 1,
        // 16-bit formats (R5G6B5, A1R5G5B5, A4R4G4B4, D16, etc.)
        0x02 | 0x03 | 0x04 | 0x05 | 0x10 | 0x11 | 0x2C => 2,
        // 32-bit default (A8R8G8B8, X8R8G8B8, LinearA8R8G8B8, D24S8, etc.)
        _ => 4,
    }
}

/// Computes the backing byte size for a 2D Xbox surface/texture format.
pub(crate) fn surface_byte_len(width: u32, height: u32, format: u32) -> usize {
    let w = width.max(1) as usize;
    let h = height.max(1) as usize;
    match format {
        // DXT1 (8 bytes per 4x4 block)
        0x0C => w.div_ceil(4) * h.div_ceil(4) * 8,
        // DXT2/3/4/5 (16 bytes per 4x4 block)
        0x0E | 0x0F => w.div_ceil(4) * h.div_ceil(4) * 16,
        _ => w * h * (bytes_per_pixel(format) as usize),
    }
}

/// Registers all resource-management shims into `table`.
pub fn register(table: &mut DispatchTable, ctx: Arc<D3d8Context>) {
    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_CreateTexture",
            Arc::new(move |cpu, mem, _| {
                // (Width, Height, Levels, Usage, Format, Pool, ppTexture)
                let width = read_stack_arg(cpu, mem, 0)?.max(1);
                let height = read_stack_arg(cpu, mem, 1)?.max(1);
                let format = read_stack_arg(cpu, mem, 4)?;
                let pp_texture = read_stack_arg(cpu, mem, 6)?;

                let byte_len = surface_byte_len(width, height, format);
                let mut st = c.state.lock().unwrap();
                let va = alloc_guest_region(&mut st, mem, D3D_RESOURCE_HEADER_SIZE, 16);
                let data_va = alloc_guest_region(&mut st, mem, byte_len, 64);

                write_d3d_resource_header(mem, va, 1, data_va, 0, format, byte_len as u32)?;
                st.resources.insert(
                    va,
                    D3dResourceInfo {
                        va,
                        data_va,
                        byte_len,
                        width,
                        height,
                        format,
                        ref_count: 1,
                    },
                );

                if pp_texture != 0 {
                    mem.write_u32(pp_texture, va)?;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 28 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_CreateVertexBuffer",
            Arc::new(move |cpu, mem, _| {
                // (Length, Usage, FVF, Pool, ppVertexBuffer)
                let length = read_stack_arg(cpu, mem, 0)? as usize;
                let fvf = read_stack_arg(cpu, mem, 2)?;
                let pp_vb = read_stack_arg(cpu, mem, 4)?;

                let mut st = c.state.lock().unwrap();
                let va = alloc_guest_region(&mut st, mem, D3D_RESOURCE_HEADER_SIZE, 16);
                let data_va = alloc_guest_region(&mut st, mem, length, 16);

                write_d3d_resource_header(mem, va, 1, data_va, 0, fvf, length as u32)?;
                st.resources.insert(
                    va,
                    D3dResourceInfo {
                        va,
                        data_va,
                        byte_len: length,
                        width: length as u32,
                        height: 1,
                        format: fvf,
                        ref_count: 1,
                    },
                );

                if pp_vb != 0 {
                    mem.write_u32(pp_vb, va)?;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 20 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_CreateIndexBuffer",
            Arc::new(move |cpu, mem, _| {
                // (Length, Usage, Format, Pool, ppIndexBuffer)
                let length = read_stack_arg(cpu, mem, 0)? as usize;
                let format = read_stack_arg(cpu, mem, 2)?;
                let pp_ib = read_stack_arg(cpu, mem, 4)?;

                let mut st = c.state.lock().unwrap();
                let va = alloc_guest_region(&mut st, mem, D3D_RESOURCE_HEADER_SIZE, 16);
                let data_va = alloc_guest_region(&mut st, mem, length, 16);

                write_d3d_resource_header(mem, va, 1, data_va, 0, format, length as u32)?;
                st.resources.insert(
                    va,
                    D3dResourceInfo {
                        va,
                        data_va,
                        byte_len: length,
                        width: length as u32,
                        height: 1,
                        format,
                        ref_count: 1,
                    },
                );

                if pp_ib != 0 {
                    mem.write_u32(pp_ib, va)?;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 20 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DResource_AddRef",
            Arc::new(move |cpu, mem, _| {
                // (pResource)
                let res_va = read_stack_arg(cpu, mem, 0)?;
                let new_count = if res_va != 0 {
                    let mut st = c.state.lock().unwrap();
                    if let Some(info) = st.resources.get_mut(&res_va) {
                        info.ref_count = info.ref_count.saturating_add(1);
                        let rc = info.ref_count;
                        mem.write_u32(res_va, rc)?;
                        rc
                    } else {
                        let rc = mem.read_u32(res_va)?.saturating_add(1);
                        mem.write_u32(res_va, rc)?;
                        rc
                    }
                } else {
                    0
                };
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, new_count)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DResource_Release",
            Arc::new(move |cpu, mem, _| {
                // (pResource)
                let res_va = read_stack_arg(cpu, mem, 0)?;
                let mut evict_range = None;
                let new_count = if res_va != 0 {
                    let mut st = c.state.lock().unwrap();
                    if let Some(info) = st.resources.get_mut(&res_va) {
                        info.ref_count = info.ref_count.saturating_sub(1);
                        let rc = info.ref_count;
                        mem.write_u32(res_va, rc)?;
                        if rc == 0 {
                            evict_range = Some((info.data_va, info.byte_len));
                            st.resources.remove(&res_va);
                        }
                        rc
                    } else {
                        let rc = mem.read_u32(res_va)?.saturating_sub(1);
                        mem.write_u32(res_va, rc)?;
                        rc
                    }
                } else {
                    0
                };

                if let Some((data_va, byte_len)) = evict_range {
                    let mut bridge = c.bridge.lock().unwrap();
                    let mut gpu = c.gpu.lock().unwrap();
                    bridge.invalidate_guest_range(&mut *gpu, data_va, byte_len);
                }

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, new_count)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DTexture_LockRect",
            Arc::new(move |cpu, mem, _| {
                // (pTexture, Level, pLockedRect, pRect, Flags)
                let tex_va = read_stack_arg(cpu, mem, 0)?;
                let p_locked_rect = read_stack_arg(cpu, mem, 2)?;

                if tex_va != 0 {
                    let (data_va, pitch) = {
                        let st = c.state.lock().unwrap();
                        if let Some(info) = st.resources.get(&tex_va) {
                            let row_bytes = info.width.max(1) * bytes_per_pixel(info.format);
                            (info.data_va, row_bytes)
                        } else {
                            let data = mem.read_u32(tex_va.wrapping_add(4))?;
                            (data, 0)
                        }
                    };
                    let lock_count = mem.read_u32(tex_va.wrapping_add(8))?.saturating_add(1);
                    mem.write_u32(tex_va.wrapping_add(8), lock_count)?;

                    if p_locked_rect != 0 {
                        mem.write_u32(p_locked_rect, pitch)?;
                        mem.write_u32(p_locked_rect.wrapping_add(4), data_va)?;
                    }
                }

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 20 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DTexture_UnlockRect",
            Arc::new(move |cpu, mem, _| {
                // (pTexture, Level)
                let tex_va = read_stack_arg(cpu, mem, 0)?;
                if tex_va != 0 {
                    let lock_count = mem.read_u32(tex_va.wrapping_add(8))?.saturating_sub(1);
                    mem.write_u32(tex_va.wrapping_add(8), lock_count)?;

                    let range = {
                        let st = c.state.lock().unwrap();
                        st.resources
                            .get(&tex_va)
                            .map(|info| (info.data_va, info.byte_len))
                    };
                    let (data_va, byte_len) = match range {
                        Some(pair) => pair,
                        None => (
                            mem.read_u32(tex_va.wrapping_add(4))?,
                            mem.read_u32(tex_va.wrapping_add(16))? as usize,
                        ),
                    };

                    let mut bridge = c.bridge.lock().unwrap();
                    let mut gpu = c.gpu.lock().unwrap();
                    bridge.invalidate_guest_range(&mut *gpu, data_va, byte_len);
                }

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 8 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DVertexBuffer_Lock",
            Arc::new(move |cpu, mem, _| {
                // (pVertexBuffer, OffsetToLock, SizeToLock, ppbData, Flags)
                let vb_va = read_stack_arg(cpu, mem, 0)?;
                let offset = read_stack_arg(cpu, mem, 1)?;
                let ppb_data = read_stack_arg(cpu, mem, 3)?;

                if vb_va != 0 {
                    let data_va = {
                        let st = c.state.lock().unwrap();
                        if let Some(info) = st.resources.get(&vb_va) {
                            info.data_va
                        } else {
                            mem.read_u32(vb_va.wrapping_add(4))?
                        }
                    };
                    let lock_count = mem.read_u32(vb_va.wrapping_add(8))?.saturating_add(1);
                    mem.write_u32(vb_va.wrapping_add(8), lock_count)?;

                    if ppb_data != 0 {
                        mem.write_u32(ppb_data, data_va.wrapping_add(offset))?;
                    }
                }

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 20 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let _c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DVertexBuffer_Unlock",
            Arc::new(move |cpu, mem, _| {
                // (pVertexBuffer)
                let vb_va = read_stack_arg(cpu, mem, 0)?;
                if vb_va != 0 {
                    let lock_count = mem.read_u32(vb_va.wrapping_add(8))?.saturating_sub(1);
                    mem.write_u32(vb_va.wrapping_add(8), lock_count)?;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, S_OK)?;
                Ok(())
            }),
        );
    }
}
