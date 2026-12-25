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

/// The 60 DWORDs of a retail D3DPIXELSHADERDEF. Stage constants occupy
/// two arrays. The final combiner has its own pair and mapping nibbles.
pub(crate) struct PixelProgram {
    pub state: CombinerState,
    pub modes: u32,
    words: [u32; 60],
}

impl PixelProgram {
    /// With fixed pixel processing, disabling stage zero stops the entire
    /// texture cascade. Impact debris still uses the vertex program's oD0
    /// even when a texture from the preceding textured draw remains bound.
    pub fn fixed_stage(stage: &[u32; 32]) -> Option<Self> {
        let mut state = CombinerState::default();
        match (stage[12], stage[14], stage[15], stage[16], stage[18]) {
            (1, ..) => {
                state.final_cw0 = 0x0000_0400; // v0.rgb
                state.final_cw1 = 0x0000_1480; // v0.a
            }
            // Light sprites use MODULATE2X with the texture in both RGB
            // arguments and SELECTARG1 with texture alpha.
            (5, 2, 2, 2, 2) => {
                state.num_stages = 1;
                state.bound_textures = 1;
                state.stages[0] = CombinerStage {
                    rgb_icw: 0x0808_0000,
                    rgb_ocw: 0x0001_00c0,
                    alpha_icw: 0x1820_0000,
                    alpha_ocw: 0x0000_00c0,
                };
            }
            _ => return None,
        }
        Some(Self {
            modes: u32::from(state.bound_textures),
            state,
            words: [0; 60],
        })
    }

    pub fn read(mem: &GuestMemory, p_def: u32) -> Option<Self> {
        if p_def == 0 {
            return None;
        }
        let mut bytes = [0; 240];
        mem.read_bytes(p_def, &mut bytes).ok()?;
        let words: [u32; 60] = std::array::from_fn(|i| {
            u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
        });
        let count = (words[53] & 15) as u8; // +0xD4
        if count > 8 {
            return None;
        }
        let modes = words[54]; // +0xD8
        let mut state = CombinerState {
            num_stages: count,
            final_cw0: words[8],
            final_cw1: words[9],
            ..Default::default()
        };
        for (i, stage) in state.stages.iter_mut().take(count as usize).enumerate() {
            *stage = CombinerStage {
                alpha_icw: words[i],
                alpha_ocw: words[26 + i],
                rgb_icw: words[34 + i],
                rgb_ocw: words[45 + i],
            };
        }
        for i in 0..4 {
            if (modes >> (5 * i)) & 31 != 0 {
                state.bound_textures |= 1 << i;
            }
        }
        Some(Self {
            state,
            modes,
            words,
        })
    }

    pub fn constants(&self, st: &crate::D3d8HleState) -> [[f32; 4]; 18] {
        std::array::from_fn(|i| {
            let bank = i % 2;
            let stage = i / 2;
            let (mapping, packed) = if stage == 8 {
                (self.words[59] >> (4 * bank), self.words[43 + bank])
            } else {
                (
                    self.words[57 + bank] >> (4 * stage),
                    self.words[10 + bank * 8 + stage],
                )
            };
            let reg = (mapping & 15) as usize;
            if st.ps_constants_written & (1 << reg) != 0 {
                st.ps_constants[reg].map(|v| {
                    if v.is_finite() {
                        v.clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                })
            } else {
                [16, 8, 0, 24].map(|shift| ((packed >> shift) & 255) as f32 / 255.0)
            }
        })
    }
}

pub fn parse_pixel_shader_def(mem: &GuestMemory, p_def: u32) -> CombinerState {
    PixelProgram::read(mem, p_def)
        .map(|p| p.state)
        .unwrap_or_default()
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
                crate::pushbuffer::flush_pending_guest_pushbuffer(mem, &c)?;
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
                crate::pushbuffer::flush_pending_guest_pushbuffer(mem, &c)?;
                let mut st = c.state.lock().unwrap();
                // SetPixelShader emits both packed constant arrays and the final
                // pair from the definition. Only later writes override them.
                st.active_pixel_shader = handle;
                st.ps_constants_written = 0;
                if st.p_device_va != 0 {
                    mem.write_u32(st.p_device_va.wrapping_add(0x784), handle)?;
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 4 }, S_OK)?;
                Ok(())
            }),
        );
    }

    for (name, xdk) in [
        ("D3DDevice_SetPixelShaderConstant", false),
        ("D3DDevice_SetPixelShaderConstant_xdk", true),
    ] {
        let c = Arc::clone(&ctx);
        table.register_native_symbol(
            name,
            Arc::new(move |cpu, mem, _| {
                let (reg, data, count, stack_bytes) = if xdk {
                    (cpu.ecx, read_stack_arg(cpu, mem, 0)?, cpu.eax, 4)
                } else {
                    (
                        read_stack_arg(cpu, mem, 0)?,
                        read_stack_arg(cpu, mem, 1)?,
                        read_stack_arg(cpu, mem, 2)?,
                        12,
                    )
                };
                crate::pushbuffer::flush_pending_guest_pushbuffer(mem, &c)?;
                let mut st = c.state.lock().unwrap();
                write_constants(mem, &mut st.ps_constants, reg, data, count)?;
                if data != 0 {
                    for i in reg..reg.saturating_add(count).min(16) {
                        st.ps_constants_written |= 1 << i;
                    }
                }
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes }, S_OK)?;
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
        mem.write_u32(base + 0x88, 0x3333_4444).unwrap(); // PSRGBInputs[0]
        mem.write_u32(base + 0xD4, 2).unwrap(); // PSCombinerCount = 2
        mem.write_u32(base + 0xD8, 0x0000_0021).unwrap(); // stage 0=1, stage 1=1
        mem.write_u32(base + 0x20, 0x5555_6666).unwrap(); // final cw0
        mem.write_u32(base + 0x24, 0x7777_8888).unwrap(); // final cw1
        mem.write_u32(base + 0x68, 0xAAAA_BBBB).unwrap(); // PSAlphaOutputs[0]
        mem.write_u32(base + 0xB4, 0xCCCC_DDDD).unwrap(); // PSRGBOutputs[0]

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
