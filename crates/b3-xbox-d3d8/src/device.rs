//! Xbox D3D8 device creation, surface accessors, clear, viewport, scissor, and present shims.

use std::sync::Arc;

use b3_gpu_bridge::encoder::GuestSurface;
use b3_runtime::{Abi, DispatchTable, GuestMemory, read_stack_arg, return_with_abi};

use crate::resources::{
    D3D_RESOURCE_HEADER_SIZE, alloc_guest_region, surface_byte_len, write_d3d_resource_header,
};
use crate::{D3d8Context, D3dResourceInfo, PUSHBUFFER_RING_SIZE};

const D3DDEVICE_STRUCT_SIZE: usize = 0x24A0;
// Xbox Clear uses separate RGBA bits and the low two bits for depth/stencil.
const D3DCLEAR_TARGET: u32 = 0xF0;
const D3DCLEAR_ZBUFFER: u32 = 0x01;
const D3DCLEAR_STENCIL: u32 = 0x02;
const S_OK: u32 = 0;

/// Offset of `m_pPush` inside the guest `D3DDevice` struct.
pub const D3DDEVICE_PUSH_OFFSET: u32 = 0x00;
/// Offset of `m_pPushLimit` inside the guest `D3DDevice` struct.
pub const D3DDEVICE_PUSH_LIMIT_OFFSET: u32 = 0x04;

/// A linear scene surface can match the back buffer dimensions and still
/// be sampled by a subsequent pass. Only the actual back buffer is displayed.
fn offscreen_target(mem: &GuestMemory, rt: u32, back_buffer: u32) -> Option<(GuestSurface, u32)> {
    if rt == 0 || rt == back_buffer || mem.read_u32(rt).ok()? & 0x0007_0000 != 0x0005_0000 {
        return None;
    }
    let data = mem.read_u32(rt.checked_add(4)?).ok()?;
    let format = mem.read_u32(rt.checked_add(12)?).ok()?;
    let size = mem.read_u32(rt.checked_add(16)?).ok()?;
    if data == 0 || format == 0 {
        return None;
    }
    let (width, height) = if size != 0 {
        ((size & 0xFFF) + 1, ((size >> 12) & 0xFFF) + 1)
    } else {
        (1 << ((format >> 20) & 15), 1 << ((format >> 24) & 15))
    };
    if width > 4096 || height > 4096 {
        return None;
    }
    // A face has its own Data pointer and a parent cube at +0x14. XDK 5849
    // stores the six single-level A8R8G8B8 faces consecutively.
    if format & 4 != 0 && (format >> 8) & 0xff == 6 && (format >> 16) & 15 == 1 && width == height {
        let parent = mem.read_u32(rt.checked_add(20)?).ok()?;
        if parent != 0 && mem.read_u32(parent).ok()? & 0x70000 == 0x40000 {
            let base = mem.read_u32(parent.checked_add(4)?).ok()?;
            let bytes = width * height * 4;
            if base != 0
                && let Some(delta) = data.checked_sub(base)
                && delta.is_multiple_of(bytes)
                && delta / bytes < 6
            {
                return Some((
                    GuestSurface {
                        data: base,
                        width,
                        height,
                        cube: true,
                    },
                    delta / bytes,
                ));
            }
        }
    }
    Some((GuestSurface::flat(data, width, height), 0))
}

/// Registers all device-lifecycle and frame-control shims into `table`.
pub fn register(table: &mut DispatchTable, ctx: Arc<D3d8Context>) {
    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "Direct3D_CreateDevice",
            Arc::new(move |cpu, mem, _| {
                // (Adapter, DeviceType, Unused, BehaviorFlags, pPresentationParameters, ppReturnedDeviceInterface)
                let pp_params = read_stack_arg(cpu, mem, 4)?;
                let pp_device = read_stack_arg(cpu, mem, 5)?;

                let (width, height, bb_format, ds_format) = if pp_params != 0 {
                    let w = mem.read_u32(pp_params).unwrap_or(640).max(1);
                    let h = mem.read_u32(pp_params.wrapping_add(4)).unwrap_or(480).max(1);
                    let bb_fmt = mem.read_u32(pp_params.wrapping_add(8)).unwrap_or(0x06);
                    let ds_fmt = mem.read_u32(pp_params.wrapping_add(0x24)).unwrap_or(0x2A);
                    (w, h, bb_fmt, ds_fmt)
                } else {
                    (640, 480, 0x06, 0x2A)
                };

                let mut st = c.state.lock().unwrap();
                let p_device_va = alloc_guest_region(&mut st, mem, D3DDEVICE_STRUCT_SIZE, 16);
                let push_base_va = alloc_guest_region(&mut st, mem, PUSHBUFFER_RING_SIZE, 4096);
                let push_limit_va = push_base_va.wrapping_add(PUSHBUFFER_RING_SIZE as u32);

                mem.write_u32(p_device_va.wrapping_add(D3DDEVICE_PUSH_OFFSET), push_base_va)?;
                mem.write_u32(
                    p_device_va.wrapping_add(D3DDEVICE_PUSH_LIMIT_OFFSET),
                    push_limit_va,
                )?;

                // Allocate back buffer surface header + pixel storage.
                let bb_bytes = surface_byte_len(width, height, bb_format);
                let bb_va = alloc_guest_region(&mut st, mem, D3D_RESOURCE_HEADER_SIZE, 16);
                let bb_data_va = alloc_guest_region(&mut st, mem, bb_bytes, 64);
                write_d3d_resource_header(mem, bb_va, 1, bb_data_va, 0, bb_format, bb_bytes as u32)?;
                st.resources.insert(
                    bb_va,
                    D3dResourceInfo {
                        va: bb_va,
                        data_va: bb_data_va,
                        byte_len: bb_bytes,
                        width,
                        height,
                        format: bb_format,
                        ref_count: 1,
                    },
                );

                // Allocate depth/stencil surface header + buffer storage.
                let ds_bytes = surface_byte_len(width, height, ds_format);
                let ds_va = alloc_guest_region(&mut st, mem, D3D_RESOURCE_HEADER_SIZE, 16);
                let ds_data_va = alloc_guest_region(&mut st, mem, ds_bytes, 64);
                write_d3d_resource_header(mem, ds_va, 1, ds_data_va, 0, ds_format, ds_bytes as u32)?;
                st.resources.insert(
                    ds_va,
                    D3dResourceInfo {
                        va: ds_va,
                        data_va: ds_data_va,
                        byte_len: ds_bytes,
                        width,
                        height,
                        format: ds_format,
                        ref_count: 1,
                    },
                );

                st.p_device_va = p_device_va;
                st.push_base_va = push_base_va;
                st.push_limit_va = push_limit_va;
                st.last_consumed_push_va = push_base_va;
                st.back_buffer_va = bb_va;
                st.render_target_va = bb_va;
                st.depth_stencil_va = ds_va;
                let dummy_ps_va = alloc_guest_region(&mut st, mem, 0x100, 16);
                let dummy_dma_va = alloc_guest_region(&mut st, mem, 0x100, 16);
                mem.write_u32(p_device_va.wrapping_add(0x0024), push_base_va)?;
                mem.write_u32(p_device_va.wrapping_add(0x0028), push_limit_va)?;
                mem.write_u32(p_device_va.wrapping_add(0x0030), dummy_dma_va)?;
                mem.write_u32(p_device_va.wrapping_add(0x0794), dummy_ps_va)?;
                mem.write_u32(p_device_va.wrapping_add(0x1A04), bb_va)?;
                mem.write_u32(p_device_va.wrapping_add(0x1A08), ds_va)?;
                mem.write_u32(p_device_va.wrapping_add(0x1A14), bb_va)?;
                mem.write_u32(p_device_va.wrapping_add(0x1A18), bb_va)?;
                // Populate linear surface size (+0x10) as `(height-1)<<12 | (width-1)` for XDK 5849 queries.
                let packed_wh = ((height.saturating_sub(1) & 0xFFF) << 12) | (width.saturating_sub(1) & 0xFFF);
                mem.write_u32(bb_va.wrapping_add(0x10), packed_wh)?;
                st.viewport = [0.0, 0.0, width as f32, height as f32, 0.0, 1.0];

                if pp_device != 0 {
                    mem.write_u32(pp_device, p_device_va)?;
                }

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 24 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_GetBackBuffer",
            Arc::new(move |cpu, mem, _| {
                // (BackBuffer, Type, ppBackBuffer)
                let pp_back_buffer = read_stack_arg(cpu, mem, 2)?;
                let bb_va = {
                    let mut st = c.state.lock().unwrap();
                    let va = st.back_buffer_va;
                    if let Some(info) = st.resources.get_mut(&va) {
                        info.ref_count = info.ref_count.saturating_add(1);
                        let rc = info.ref_count;
                        let _ = mem.write_u32(va, rc);
                    }
                    va
                };
                if pp_back_buffer != 0 {
                    mem.write_u32(pp_back_buffer, bb_va)?;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_GetDepthStencilSurface",
            Arc::new(move |cpu, mem, _| {
                // (ppZStencilSurface)
                let pp_ds = read_stack_arg(cpu, mem, 0)?;
                let ds_va = {
                    let mut st = c.state.lock().unwrap();
                    let va = st.depth_stencil_va;
                    if let Some(info) = st.resources.get_mut(&va) {
                        info.ref_count = info.ref_count.saturating_add(1);
                        let rc = info.ref_count;
                        let _ = mem.write_u32(va, rc);
                    }
                    va
                };
                if pp_ds != 0 {
                    mem.write_u32(pp_ds, ds_va)?;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetRenderTarget",
            Arc::new(move |cpu, mem, _| {
                // (pRenderTarget, pNewZStencil)
                let rt_va = read_stack_arg(cpu, mem, 0)?;
                let ds_va = read_stack_arg(cpu, mem, 1)?;
                crate::pushbuffer::flush_pending_guest_pushbuffer(mem, &c)?;
                let mut st = c.state.lock().unwrap();
                // The XDK keeps the current color surface on NULL, but detaches
                // depth on NULL. Lifted code also reads and writes these fields.
                let device = st.p_device_va;
                let color = if rt_va != 0 {
                    rt_va
                } else if device != 0 {
                    mem.read_u32(device + 0x1A04)?
                } else {
                    st.render_target_va
                };
                if device != 0 {
                    mem.write_u32(device + 0x1A04, color)?;
                    mem.write_u32(device + 0x1A08, ds_va)?;
                }
                st.render_target_va = color;
                st.depth_stencil_va = ds_va;
                let target = offscreen_target(mem, color, st.back_buffer_va);
                let mut bridge = c.bridge.lock().unwrap();
                let mut gpu = c.gpu.lock().unwrap();
                bridge.set_render_target(&mut *gpu, target);
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 8 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_Clear",
            Arc::new(move |cpu, mem, _| {
                // (Count, pRects, Flags, Color, Z, Stencil)
                let flags = read_stack_arg(cpu, mem, 2)?;
                let color_argb = read_stack_arg(cpu, mem, 3)?;
                let z_bits = read_stack_arg(cpu, mem, 4)?;
                let stencil_val = (read_stack_arg(cpu, mem, 5)? & 0xFF) as u8;

                let color = if (flags & D3DCLEAR_TARGET) != 0 {
                    let a = ((color_argb >> 24) & 0xFF) as f32 / 255.0;
                    let r = ((color_argb >> 16) & 0xFF) as f32 / 255.0;
                    let g = ((color_argb >> 8) & 0xFF) as f32 / 255.0;
                    let b = (color_argb & 0xFF) as f32 / 255.0;
                    Some([r, g, b, a])
                } else {
                    None
                };
                let depth = if (flags & D3DCLEAR_ZBUFFER) != 0 {
                    Some(f32::from_bits(z_bits))
                } else {
                    None
                };
                let stencil = if (flags & D3DCLEAR_STENCIL) != 0 {
                    Some(stencil_val)
                } else {
                    None
                };

                let mut bridge = c.bridge.lock().unwrap();
                let mut gpu = c.gpu.lock().unwrap();
                if let Some(rgba) = color {
                    bridge.clear(&mut *gpu, rgba, depth, stencil);
                } else if depth.is_some() || stencil.is_some() {
                    gpu.clear_depth_stencil(depth.unwrap_or(1.0), stencil.unwrap_or(0));
                }

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 24 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_Present",
            Arc::new(move |cpu, mem, _| {
                // (pSourceRect, pDestRect, hDestWindowOverride, pDirtyRegion)
                crate::pushbuffer::flush_pending_guest_pushbuffer(mem, &c)?;
                let viewport = {
                    let mut st = c.state.lock().unwrap();
                    st.frame_count = st.frame_count.saturating_add(1);
                    st.viewport
                };
                let mut bridge = c.bridge.lock().unwrap();
                let mut gpu = c.gpu.lock().unwrap();
                bridge.present_with_viewport(&mut *gpu, viewport);

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 16 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_Swap",
            Arc::new(move |cpu, mem, _| {
                // (Flags)
                crate::pushbuffer::flush_pending_guest_pushbuffer(mem, &c)?;
                let viewport = {
                    let mut st = c.state.lock().unwrap();
                    st.frame_count = st.frame_count.saturating_add(1);
                    st.viewport
                };
                let mut bridge = c.bridge.lock().unwrap();
                let mut gpu = c.gpu.lock().unwrap();
                bridge.present_with_viewport(&mut *gpu, viewport);

                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetViewport",
            Arc::new(move |cpu, mem, _| {
                // (pViewport)
                let vp_va = read_stack_arg(cpu, mem, 0)?;
                if vp_va != 0 {
                    crate::pushbuffer::flush_pending_guest_pushbuffer(mem, &c)?;
                    let x = mem.read_u32(vp_va)? as f32;
                    let y = mem.read_u32(vp_va.wrapping_add(4))? as f32;
                    let w = mem.read_u32(vp_va.wrapping_add(8))? as f32;
                    let h = mem.read_u32(vp_va.wrapping_add(12))? as f32;
                    let min_z = mem.read_f32(vp_va.wrapping_add(16))?;
                    let max_z = mem.read_f32(vp_va.wrapping_add(20))?;
                    {
                        let mut st = c.state.lock().unwrap();
                        st.viewport = [x, y, w, h, min_z, max_z];
                    }
                    let mut gpu = c.gpu.lock().unwrap();
                    gpu.set_viewport(x, y, w, h, min_z, max_z);
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetScissors",
            Arc::new(move |cpu, mem, _| {
                // (Count, Exclusive, pRects)
                let count = read_stack_arg(cpu, mem, 0)?;
                let rects_va = read_stack_arg(cpu, mem, 2)?;
                if count > 0 && rects_va != 0 {
                    let x1 = mem.read_u32(rects_va)? as i32;
                    let y1 = mem.read_u32(rects_va.wrapping_add(4))? as i32;
                    let x2 = mem.read_u32(rects_va.wrapping_add(8))? as i32;
                    let y2 = mem.read_u32(rects_va.wrapping_add(12))? as i32;
                    let width = x2.saturating_sub(x1).max(0) as u32;
                    let height = y2.saturating_sub(y1).max(0) as u32;
                    {
                        let mut st = c.state.lock().unwrap();
                        st.scissor = [x1, y1, width as i32, height as i32];
                    }
                    let mut gpu = c.gpu.lock().unwrap();
                    gpu.set_scissor(x1, y1, width, height);
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }
}
