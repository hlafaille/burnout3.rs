//! Xbox D3D8 vertex and pixel shader creation, binding, and constant-bank shims.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_gpu_bridge::combiners::{CombinerState, build_fragment_wgsl};
use b3_gpu_bridge::vsh11::{MAX_VSH11_INSTRUCTIONS, translate_xbox_vsh11_to_wgsl};
use b3_runtime::{Abi, DispatchTable, GuestMemory, read_stack_arg, return_with_abi};

use crate::D3d8Context;

const S_OK: u32 = 0;
const MAX_VS_CONSTANTS: usize = 192;
const MAX_PS_CONSTANTS: usize = 16;

struct ShaderTable {
    next_handle: u32,
    vertex_shaders: HashMap<u32, String>,
    pixel_shaders: HashMap<u32, String>,
    vs_constants: [[f32; 4]; MAX_VS_CONSTANTS],
    ps_constants: [[f32; 4]; MAX_PS_CONSTANTS],
}

impl ShaderTable {
    fn new() -> Self {
        Self {
            next_handle: 1,
            vertex_shaders: HashMap::new(),
            pixel_shaders: HashMap::new(),
            vs_constants: [[0.0; 4]; MAX_VS_CONSTANTS],
            ps_constants: [[0.0; 4]; MAX_PS_CONSTANTS],
        }
    }

    fn alloc_handle(&mut self) -> u32 {
        let h = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1).max(1);
        h
    }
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
    let shaders = Arc::new(Mutex::new(ShaderTable::new()));

    {
        let st = Arc::clone(&shaders);
        table.register_native_symbol(
            "D3DDevice_CreateVertexShader",
            Arc::new(move |cpu, mem, _| {
                // (pDeclaration, pFunction, pHandle, Usage)
                let p_function = read_stack_arg(cpu, mem, 1)?;
                let p_handle = read_stack_arg(cpu, mem, 2)?;

                let insns = read_vsh11_program(mem, p_function);
                let wgsl = translate_xbox_vsh11_to_wgsl(&insns).unwrap_or_default();

                let handle = {
                    let mut table = st.lock().unwrap();
                    let h = table.alloc_handle();
                    table.vertex_shaders.insert(h, wgsl);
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
        let st = Arc::clone(&shaders);
        table.register_native_symbol(
            "D3DDevice_SetVertexShaderConstant",
            Arc::new(move |cpu, mem, _| {
                // (Register, pConstantData, ConstantCount)
                let reg = read_stack_arg(cpu, mem, 0)?;
                let data_va = read_stack_arg(cpu, mem, 1)?;
                let count = read_stack_arg(cpu, mem, 2)?;
                let mut table = st.lock().unwrap();
                write_constants(mem, &mut table.vs_constants, reg, data_va, count)?;
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let st = Arc::clone(&shaders);
        table.register_native_symbol(
            "D3DDevice_SetVertexShaderConstantFast",
            Arc::new(move |cpu, mem, _| {
                // (Register, pConstantData, ConstantCount)
                let reg = read_stack_arg(cpu, mem, 0)?;
                let data_va = read_stack_arg(cpu, mem, 1)?;
                let count = read_stack_arg(cpu, mem, 2)?;
                let mut table = st.lock().unwrap();
                write_constants(mem, &mut table.vs_constants, reg, data_va, count)?;
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }

    {
        let st = Arc::clone(&shaders);
        table.register_native_symbol(
            "D3DDevice_CreatePixelShader",
            Arc::new(move |cpu, mem, _| {
                // (pPixelShaderDef, pHandle)
                let p_def = read_stack_arg(cpu, mem, 0)?;
                let p_handle = read_stack_arg(cpu, mem, 1)?;

                let mut combiner = CombinerState::default();
                if p_def != 0 {
                    // Best-effort read of PSCombinerCount (low nibble = stage count).
                    if let Ok(count_word) = mem.read_u32(p_def.wrapping_add(0x40)) {
                        combiner.num_stages = (count_word & 0x0F).min(8) as u8;
                    }
                }
                let wgsl = build_fragment_wgsl(&combiner);

                let handle = {
                    let mut table = st.lock().unwrap();
                    let h = table.alloc_handle();
                    table.pixel_shaders.insert(h, wgsl);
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
        let st = Arc::clone(&shaders);
        table.register_native_symbol(
            "D3DDevice_SetPixelShaderConstant",
            Arc::new(move |cpu, mem, _| {
                // (Register, pConstantData, ConstantCount)
                let reg = read_stack_arg(cpu, mem, 0)?;
                let data_va = read_stack_arg(cpu, mem, 1)?;
                let count = read_stack_arg(cpu, mem, 2)?;
                let mut table = st.lock().unwrap();
                write_constants(mem, &mut table.ps_constants, reg, data_va, count)?;
                return_with_abi(cpu, mem, Abi::Stdcall { stack_bytes: 12 }, S_OK)?;
                Ok(())
            }),
        );
    }
}
