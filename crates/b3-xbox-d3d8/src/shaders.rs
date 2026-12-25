//! Xbox D3D8 vertex and pixel shader creation, binding, and constant-bank shims.

use std::sync::Arc;

use b3_gpu_bridge::combiners::{CombinerStage, CombinerState, build_fragment_wgsl};
use b3_gpu_bridge::vsh11::{MAX_VSH11_INSTRUCTIONS, translate_xbox_vsh11_to_wgsl};
use b3_runtime::{Abi, DispatchTable, GuestMemory, read_stack_arg, return_with_abi};

use crate::D3d8Context;

const S_OK: u32 = 0;

fn alloc_shader_handle(next: &mut u32) -> u32 {
    let h = *next | 1; // Xbox programmable shader handles have bit 0 set (distinguishes from FVF).
    *next = next.wrapping_add(2).max(1);
    h
}

fn read_vsh11_program(mem: &GuestMemory, func_va: u32) -> Vec<[u32; 4]> {
    let mut insns = Vec::new();
    if func_va == 0 {
        return insns;
    }
    for i in 0..MAX_VSH11_INSTRUCTIONS {
        let base = func_va.wrapping_add((i as u32) * 16);
        let Ok(w0) = mem.read_u32(base) else { break };
        let Ok(w1) = mem.read_u32(base.wrapping_add(4)) else {
            break;
        };
        let Ok(w2) = mem.read_u32(base.wrapping_add(8)) else {
            break;
        };
        let Ok(w3) = mem.read_u32(base.wrapping_add(12)) else {
            break;
        };
        insns.push([w0, w1, w2, w3]);
        if (w3 & 1) != 0 {
            break;
        }
    }
    insns
}

/// Parses an Xbox `D3DPIXELSHADERDEF` struct from guest memory into [`CombinerState`].
pub fn parse_pixel_shader_def(mem: &GuestMemory, p_def: u32) -> CombinerState {
    let mut combiner = CombinerState::default();
    if p_def == 0 {
        return combiner;
    }
    let count_word = mem.read_u32(p_def.wrapping_add(0x40)).unwrap_or(0);
    let num_stages = (count_word & 0x0F).min(8) as usize;
    combiner.num_stages = num_stages as u8;

    let mut stages: [CombinerStage; 8] = std::array::from_fn(|_| CombinerStage::default());
    for (i, stage) in stages.iter_mut().enumerate().take(num_stages) {
        let off = (i as u32) * 4;
        stage.alpha_icw = mem.read_u32(p_def.wrapping_add(off)).unwrap_or(0);
        stage.rgb_icw = mem.read_u32(p_def.wrapping_add(0x20 + off)).unwrap_or(0);
        stage.alpha_ocw = mem.read_u32(p_def.wrapping_add(0x54 + off)).unwrap_or(0);
        stage.rgb_ocw = mem.read_u32(p_def.wrapping_add(0x74 + off)).unwrap_or(0);
    }
    combiner.stages = stages;
    combiner.final_cw0 = mem.read_u32(p_def.wrapping_add(0x4C)).unwrap_or(0);
    combiner.final_cw1 = mem.read_u32(p_def.wrapping_add(0x50)).unwrap_or(0);

    // PSTextureModes (+0x44): 5 bits per stage; non-zero means stage samples a texture.
    let tex_modes = mem.read_u32(p_def.wrapping_add(0x44)).unwrap_or(0);
    let mut mask = 0u8;
    for stage in 0..4u32 {
        if ((tex_modes >> (stage * 5)) & 0x1F) != 0 {
            mask |= 1u8 << stage;
        }
    }
    combiner.bound_textures = mask;
    combiner
}

fn write_constants(
    mem: &GuestMemory,
    bank: &mut [[f32; 4]],
    start_reg: u32,
    data_va: u32,
    count: u32,
) -> Result<(), b3_runtime::MemFault> {
    if data_va == 0 || count == 0 {
        return Ok(());
    }
    let start = start_reg as usize;
    for i in 0..(count as usize) {
        let dst = start.saturating_add(i);
        if dst >= bank.len() {
            break;
        }
        let base = data_va.wrapping_add((i as u32) * 16);
        bank[dst] = [
            mem.read_f32(base)?,
            mem.read_f32(base.wrapping_add(4))?,
            mem.read_f32(base.wrapping_add(8))?,
            mem.read_f32(base.wrapping_add(12))?,
        ];
    }
    Ok(())
}

/// Registers all Xbox D3D8 vertex and pixel shader shims into `table`.
pub fn register(table: &mut DispatchTable, ctx: Arc<D3d8Context>) {
    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_CreateVertexShader",
            Arc::new(move |cpu, mem, _| {
                // (pDeclaration, pFunction, pHandle, Usage)
                let p_function = read_stack_arg(cpu, mem, 1)?;
                let p_handle = read_stack_arg(cpu, mem, 2)?;

                let insns = read_vsh11_program(mem, p_function);
                let wgsl = translate_xbox_vsh11_to_wgsl(&insns).unwrap_or_default();

                let handle = {
                    let mut st = c.state.lock().unwrap();
                    let h = alloc_shader_handle(&mut st.next_shader_handle);
                    if !wgsl.is_empty() {
                        st.vertex_shaders.insert(h, wgsl);
                    }
                    h
                };

                if p_handle != 0 {
                    mem.write_u32(p_handle, handle)?;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 16 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetVertexShader",
            Arc::new(move |cpu, mem, _| {
                // (Handle)
                let handle = read_stack_arg(cpu, mem, 0)?;
                c.state.lock().unwrap().active_vertex_shader = handle;
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetVertexShaderConstant",
            Arc::new(move |cpu, mem, _| {
                // (Register, pConstantData, ConstantCount)
                let reg = read_stack_arg(cpu, mem, 0)?;
                let data_va = read_stack_arg(cpu, mem, 1)?;
                let count = read_stack_arg(cpu, mem, 2)?;
                let mut st = c.state.lock().unwrap();
                write_constants(mem, &mut st.vs_constants, reg, data_va, count)?;
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetVertexShaderConstantFast",
            Arc::new(move |cpu, mem, _| {
                // (Register, pConstantData, ConstantCount)
                let reg = read_stack_arg(cpu, mem, 0)?;
                let data_va = read_stack_arg(cpu, mem, 1)?;
                let count = read_stack_arg(cpu, mem, 2)?;
                let mut st = c.state.lock().unwrap();
                write_constants(mem, &mut st.vs_constants, reg, data_va, count)?;
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_CreatePixelShader",
            Arc::new(move |cpu, mem, _| {
                // (pPixelShaderDef, pHandle)
                let p_def = read_stack_arg(cpu, mem, 0)?;
                let p_handle = read_stack_arg(cpu, mem, 1)?;

                let combiner = parse_pixel_shader_def(mem, p_def);
                let wgsl = build_fragment_wgsl(&combiner);

                let handle = {
                    let mut st = c.state.lock().unwrap();
                    let h = alloc_shader_handle(&mut st.next_shader_handle);
                    st.pixel_shaders.insert(h, wgsl);
                    h
                };

                if p_handle != 0 {
                    mem.write_u32(p_handle, handle)?;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 8 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetPixelShader",
            Arc::new(move |cpu, mem, _| {
                // (Handle)
                let handle = read_stack_arg(cpu, mem, 0)?;
                c.state.lock().unwrap().active_pixel_shader = handle;
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            "D3DDevice_SetPixelShaderConstant",
            Arc::new(move |cpu, mem, _| {
                // (Register, pConstantData, ConstantCount)
                let reg = read_stack_arg(cpu, mem, 0)?;
                let data_va = read_stack_arg(cpu, mem, 1)?;
                let count = read_stack_arg(cpu, mem, 2)?;
                let mut st = c.state.lock().unwrap();
                write_constants(mem, &mut st.ps_constants, reg, data_va, count)?;
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::PagePerm;

    #[test]
    fn parse_pixel_shader_def_reads_combiner_words_and_tex_modes() {
        let mem = GuestMemory::new();
        let base = 0x0020_0000u32;
        mem.set_permissions(base, 0x1000, PagePerm::READ | PagePerm::WRITE);
        mem.write_u32(base + 0x00, 0x1111_2222).unwrap(); // PSAlphaInputs[0]
        mem.write_u32(base + 0x20, 0x3333_4444).unwrap(); // PSRGBInputs[0]
        mem.write_u32(base + 0x40, 2).unwrap(); // PSCombinerCount = 2
        mem.write_u32(base + 0x44, 0x0000_0021).unwrap(); // stage 0=1, stage 1=1
        mem.write_u32(base + 0x4C, 0x5555_6666).unwrap(); // final cw0
        mem.write_u32(base + 0x50, 0x7777_8888).unwrap(); // final cw1
        mem.write_u32(base + 0x54, 0xAAAA_BBBB).unwrap(); // PSAlphaOutputs[0]
        mem.write_u32(base + 0x74, 0xCCCC_DDDD).unwrap(); // PSRGBOutputs[0]

        let comb = parse_pixel_shader_def(&mem, base);
        assert_eq!(comb.num_stages, 2);
        assert_eq!(comb.stages[0].alpha_icw, 0x1111_2222);
        assert_eq!(comb.stages[0].rgb_icw, 0x3333_4444);
        assert_eq!(comb.stages[0].alpha_ocw, 0xAAAA_BBBB);
        assert_eq!(comb.stages[0].rgb_ocw, 0xCCCC_DDDD);
        assert_eq!(comb.final_cw0, 0x5555_6666);
        assert_eq!(comb.final_cw1, 0x7777_8888);
        assert_eq!(comb.bound_textures, 0b0011);
    }
}
