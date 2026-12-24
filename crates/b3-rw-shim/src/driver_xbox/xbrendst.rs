//! RenderWare 3.6 render state cache and translation to `b3_gpu_bridge::encoder::RenderStateKey`.

use std::sync::{Arc, Mutex};

use b3_gpu_bridge::encoder::RenderStateKey;
use b3_platform::gpu::{BlendFactor, CompareOp, CullMode, PrimitiveTopology};
use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

use super::RwDriverState;

/// Canonical RenderWare 3.6 `RwRenderState` enum constants (`1..=30`).
#[allow(non_snake_case)]
pub mod RwRenderState {
    pub const TEXTURERASTER: u32 = 1;
    pub const TEXTUREADDRESS: u32 = 2;
    pub const TEXTUREADDRESSU: u32 = 3;
    pub const TEXTUREADDRESSV: u32 = 4;
    pub const TEXTUREPERSPECTIVE: u32 = 5;
    pub const ZTESTENABLE: u32 = 6;
    pub const SHADEMODE: u32 = 7;
    pub const ZWRITEENABLE: u32 = 8;
    pub const TEXTUREFILTER: u32 = 9;
    pub const SRCBLEND: u32 = 10;
    pub const DESTBLEND: u32 = 11;
    pub const VERTEXALPHAENABLE: u32 = 12;
    pub const BORDERCOLOR: u32 = 13;
    pub const FOGENABLE: u32 = 14;
    pub const FOGTYPE: u32 = 15;
    pub const FOGCOLOR: u32 = 16;
    pub const FOGDENSITY: u32 = 17;
    pub const RANGEFOGENABLE: u32 = 18;
    pub const STENCILENABLE: u32 = 19;
    pub const CULLMODE: u32 = 20;
    pub const STENCILFAIL: u32 = 21;
    pub const STENCILZFAIL: u32 = 22;
    pub const ALPHATESTFUNCTION: u32 = 23;
    pub const ALPHATESTFUNCTIONREF: u32 = 24;
    pub const STENCILPASS: u32 = 25;
    pub const STENCILFUNCTION: u32 = 26;
    pub const STENCILFUNCTIONREF: u32 = 27;
    pub const STENCILFUNCTIONMASK: u32 = 28;
    pub const STENCILFUNCTIONWRITEMASK: u32 = 29;
    pub const ZBUFFERTESTFUNCTION: u32 = 30;
}

/// RenderWare 3.6 `RwBlendFunction` constants.
#[allow(non_snake_case)]
pub mod RwBlendFunction {
    pub const ZERO: u32 = 1;
    pub const ONE: u32 = 2;
    pub const SRCCOLOR: u32 = 3;
    pub const INVSRCCOLOR: u32 = 4;
    pub const SRCALPHA: u32 = 5;
    pub const INVSRCALPHA: u32 = 6;
    pub const DESTALPHA: u32 = 7;
    pub const INVDESTALPHA: u32 = 8;
    pub const DESTCOLOR: u32 = 9;
    pub const INVDESTCOLOR: u32 = 10;
    pub const SRCALPHASAT: u32 = 11;
}

/// RenderWare 3.6 `RwCullMode` constants.
#[allow(non_snake_case)]
pub mod RwCullMode {
    pub const NONE: u32 = 1;
    pub const CULLBACK: u32 = 2;
    pub const CULLFRONT: u32 = 3;
}

/// RenderWare 3.6 `RwAlphaTestFunction` / comparison function constants.
#[allow(non_snake_case)]
pub mod RwAlphaTestFunction {
    pub const NEVER: u32 = 1;
    pub const LESS: u32 = 2;
    pub const EQUAL: u32 = 3;
    pub const LESSEQUAL: u32 = 4;
    pub const GREATER: u32 = 5;
    pub const NOTEQUAL: u32 = 6;
    pub const GREATEREQUAL: u32 = 7;
    pub const ALWAYS: u32 = 8;
}

/// Converts a RenderWare blend factor constant into a [`BlendFactor`].
pub fn translate_blend_factor(rw_blend: u32) -> BlendFactor {
    match rw_blend {
        RwBlendFunction::ZERO => BlendFactor::Zero,
        RwBlendFunction::ONE => BlendFactor::One,
        RwBlendFunction::SRCCOLOR => BlendFactor::SrcColor,
        RwBlendFunction::INVSRCCOLOR => BlendFactor::OneMinusSrcColor,
        RwBlendFunction::SRCALPHA => BlendFactor::SrcAlpha,
        RwBlendFunction::INVSRCALPHA => BlendFactor::OneMinusSrcAlpha,
        RwBlendFunction::DESTALPHA => BlendFactor::DstAlpha,
        RwBlendFunction::INVDESTALPHA => BlendFactor::OneMinusDstAlpha,
        RwBlendFunction::DESTCOLOR => BlendFactor::DstColor,
        RwBlendFunction::INVDESTCOLOR => BlendFactor::OneMinusDstColor,
        RwBlendFunction::SRCALPHASAT => BlendFactor::SrcAlpha,
        _ => BlendFactor::One,
    }
}

/// Converts a RenderWare cull mode constant into a [`CullMode`].
pub fn translate_cull_mode(rw_cull: u32) -> CullMode {
    match rw_cull {
        RwCullMode::CULLBACK => CullMode::Back,
        RwCullMode::CULLFRONT => CullMode::Front,
        _ => CullMode::None,
    }
}

/// Converts a RenderWare comparison/alpha-test function constant into a [`CompareOp`].
pub fn translate_compare_op(rw_op: u32) -> CompareOp {
    match rw_op {
        RwAlphaTestFunction::NEVER => CompareOp::Never,
        RwAlphaTestFunction::LESS => CompareOp::Less,
        RwAlphaTestFunction::EQUAL => CompareOp::Equal,
        RwAlphaTestFunction::LESSEQUAL => CompareOp::LessEqual,
        RwAlphaTestFunction::GREATER => CompareOp::Greater,
        RwAlphaTestFunction::NOTEQUAL => CompareOp::NotEqual,
        RwAlphaTestFunction::GREATEREQUAL => CompareOp::GreaterEqual,
        RwAlphaTestFunction::ALWAYS => CompareOp::Always,
        _ => CompareOp::LessEqual,
    }
}

impl RwDriverState {
    /// Stores `value` for render state `state` (`1..=30`). Returns `false` if out of range.
    pub fn set_render_state(&mut self, state: u32, value: u32) -> bool {
        if (1..=30).contains(&state) {
            self.render_states[state as usize] = value;
            true
        } else {
            false
        }
    }

    /// Reads render state `state` (`1..=30`). Returns `None` if out of range.
    pub fn get_render_state(&self, state: u32) -> Option<u32> {
        if (1..=30).contains(&state) {
            Some(self.render_states[state as usize])
        } else {
            None
        }
    }

    /// Returns the translated alpha test comparison op and 8-bit reference value.
    pub fn alpha_test_state(&self) -> (CompareOp, u8) {
        let op = translate_compare_op(self.render_states[RwRenderState::ALPHATESTFUNCTION as usize]);
        let ref_val = (self.render_states[RwRenderState::ALPHATESTFUNCTIONREF as usize] & 0xFF) as u8;
        (op, ref_val)
    }

    /// Translates the active RenderWare render states and `topology` into a GPU [`RenderStateKey`].
    pub fn to_render_state_key(&self, topology: PrimitiveTopology) -> RenderStateKey {
        let cull = translate_cull_mode(self.render_states[RwRenderState::CULLMODE as usize]);
        let depth_test = self.render_states[RwRenderState::ZTESTENABLE as usize] != 0;
        let depth_write = self.render_states[RwRenderState::ZWRITEENABLE as usize] != 0;
        let depth_op =
            translate_compare_op(self.render_states[RwRenderState::ZBUFFERTESTFUNCTION as usize]);
        let blend_enabled = self.render_states[RwRenderState::VERTEXALPHAENABLE as usize] != 0;
        let src_blend = translate_blend_factor(self.render_states[RwRenderState::SRCBLEND as usize]);
        let dst_blend =
            translate_blend_factor(self.render_states[RwRenderState::DESTBLEND as usize]);

        RenderStateKey {
            cull,
            depth_test,
            depth_write,
            depth_op,
            blend_enabled,
            src_blend,
            dst_blend,
            topology,
        }
    }
}

/// Registers `rw::driver_xbox::RwRenderStateSet` and `rw::driver_xbox::RwRenderStateGet` in `table`.
pub fn register_render_state(table: &mut DispatchTable, state: Arc<Mutex<RwDriverState>>) {
    let set_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::driver_xbox::RwRenderStateSet",
        Arc::new(move |ctx, mem, _table| {
            let rs = read_stack_arg(ctx, mem, 0)?;
            let value = read_stack_arg(ctx, mem, 1)?;
            let ok = set_state
                .lock()
                .expect("RwDriverState mutex poisoned")
                .set_render_state(rs, value);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    table.register_native_symbol(
        "rw::driver_xbox::RwRenderStateGet",
        Arc::new(move |ctx, mem, _table| {
            let rs = read_stack_arg(ctx, mem, 0)?;
            let out_ptr = read_stack_arg(ctx, mem, 1)?;
            let val = state
                .lock()
                .expect("RwDriverState mutex poisoned")
                .get_render_state(rs);
            let ok = match val {
                Some(v) => {
                    if out_ptr != 0 {
                        mem.write_u32(out_ptr, v)?;
                    }
                    true
                }
                None => false,
            };
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );
}
