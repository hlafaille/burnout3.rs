//! Xbox D3D8 texture, stream, index, render-state, and transform setter shims.

use std::sync::Arc;

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

use crate::D3d8Context;

const S_OK: u32 = 0;

/// Registers all state-binding shims into `table`.
pub fn register(table: &mut DispatchTable, ctx: Arc<D3d8Context>) {
    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetTexture",
            Arc::new(move |cpu, mem, _| {
                // (Stage, pTexture)
                let stage = read_stack_arg(cpu, mem, 0)? as usize;
                let tex_va = read_stack_arg(cpu, mem, 1)?;
                crate::pushbuffer::flush_pending_guest_pushbuffer(mem, &c)?;
                if stage < 4 {
                    let mut st = c.state.lock().unwrap();
                    st.bound_textures[stage] = tex_va;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 8 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetStreamSource",
            Arc::new(move |cpu, mem, _| {
                // (StreamNumber, pStreamData, Stride)
                let stream = read_stack_arg(cpu, mem, 0)? as usize;
                let vb_va = read_stack_arg(cpu, mem, 1)?;
                let stride = read_stack_arg(cpu, mem, 2)?;
                if stream < 16 {
                    let mut st = c.state.lock().unwrap();
                    st.vertex_streams[stream] = (vb_va, stride);
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetIndices",
            Arc::new(move |cpu, mem, _| {
                // (pIndexData, BaseVertexIndex)
                let ib_va = read_stack_arg(cpu, mem, 0)?;
                let base = read_stack_arg(cpu, mem, 1)?;
                let mut st = c.state.lock().unwrap();
                st.indices_va = ib_va;
                st.indices_base = base;
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 8 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetRenderState_Simple",
            Arc::new(move |cpu, mem, _| {
                // (State, Value)
                let state_idx = read_stack_arg(cpu, mem, 0)? as usize;
                let value = read_stack_arg(cpu, mem, 1)?;
                if state_idx < 192 {
                    let mut st = c.state.lock().unwrap();
                    st.render_states[state_idx] = value;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 8 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetRenderState_Deferred",
            Arc::new(move |cpu, mem, _| {
                // (State, Value)
                let state_idx = read_stack_arg(cpu, mem, 0)? as usize;
                let value = read_stack_arg(cpu, mem, 1)?;
                if state_idx < 192 {
                    let mut st = c.state.lock().unwrap();
                    st.render_states[state_idx] = value;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 8 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetTextureStageState_NotInline",
            Arc::new(move |cpu, mem, _| {
                // (Stage, Type, Value)
                let stage = read_stack_arg(cpu, mem, 0)? as usize;
                let ty = read_stack_arg(cpu, mem, 1)? as usize;
                let value = read_stack_arg(cpu, mem, 2)?;
                if stage < 4 && ty < 32 {
                    let mut st = c.state.lock().unwrap();
                    st.tex_stage_states[stage][ty] = value;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetTransform",
            Arc::new(move |cpu, mem, _| {
                // (State, pMatrix)
                let xf_idx = read_stack_arg(cpu, mem, 0)? as usize;
                let matrix_va = read_stack_arg(cpu, mem, 1)?;
                if xf_idx < 4 && matrix_va != 0 {
                    let mut mat = [0.0f32; 16];
                    for (i, slot) in mat.iter_mut().enumerate() {
                        *slot = mem.read_f32(matrix_va.wrapping_add((i as u32) * 4))?;
                    }
                    let mut st = c.state.lock().unwrap();
                    st.transforms[xf_idx] = mat;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 8 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetPalette",
            Arc::new(move |cpu, mem, _| {
                // (Stage, pPalette)
                let stage = read_stack_arg(cpu, mem, 0)? as usize;
                let pal_va = read_stack_arg(cpu, mem, 1)?;
                crate::pushbuffer::flush_pending_guest_pushbuffer(mem, &c)?;
                if stage < 4 {
                    let mut st = c.state.lock().unwrap();
                    st.bound_palettes[stage] = pal_va;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 8 }, S_OK)?;
                Ok(())
            }),
        );
    }
}
