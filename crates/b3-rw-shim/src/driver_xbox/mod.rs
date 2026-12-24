//! RenderWare 3.6 Xbox device driver shims (`b3_rw_shim::driver_xbox`).

use std::sync::{Arc, Mutex};

use b3_runtime::DispatchTable;

pub mod osintf;
pub mod xb2drend;
pub mod xbcache;
pub mod xbconvrt;
pub mod xbdevice;
pub mod xbmemory;
pub mod xbraster;
pub mod xbrendst;
pub mod xbsprite;
pub mod xbtexdic;

pub use xbdevice::{
    NUM_STANDARD_FUNCTIONS, RW_DEVICE_SYSTEM_CLOSE, RW_DEVICE_SYSTEM_FINALIZESTART,
    RW_DEVICE_SYSTEM_FOCUS, RW_DEVICE_SYSTEM_GETMODEINFO, RW_DEVICE_SYSTEM_GETNUMMODES,
    RW_DEVICE_SYSTEM_GETTEXMEMSIZE, RW_DEVICE_SYSTEM_INITIATESTOP, RW_DEVICE_SYSTEM_OPEN,
    RW_DEVICE_SYSTEM_REGISTER, RW_DEVICE_SYSTEM_STANDARDS, RW_DEVICE_SYSTEM_START,
    RW_DEVICE_SYSTEM_STOP, RW_DEVICE_SYSTEM_USEMODE, RW_DEVICE_ZBUFFER_FAR_OFFSET,
    RW_DEVICE_ZBUFFER_NEAR_OFFSET,
};
pub use xbrendst::{RwAlphaTestFunction, RwBlendFunction, RwCullMode, RwRenderState};

/// Default Xbox framebuffer width in pixels.
pub const DEFAULT_SCREEN_WIDTH: u32 = 640;

/// Default Xbox framebuffer height in pixels.
pub const DEFAULT_SCREEN_HEIGHT: u32 = 480;

/// Shared state for the RenderWare 3.6 Xbox device driver shim layer.
#[derive(Clone, Debug)]
pub struct RwDriverState {
    /// Cached RenderWare render state values indexed by `RwRenderState::*` (`1..=30`).
    pub render_states: [u32; 32],
    /// Guest virtual address of the registered `RwDevice` struct.
    pub device_va: u32,
    /// Guest virtual address of the populated standards function pointer table.
    pub standards_va: u32,
    /// Synthetic thunk VAs for the 29 RenderWare standard callbacks.
    pub standard_thunks: [u32; NUM_STANDARD_FUNCTIONS],
    /// Active display mode width in pixels.
    pub screen_width: u32,
    /// Active display mode height in pixels.
    pub screen_height: u32,
    /// Whether `rwDEVICESYSTEMOPEN` has succeeded.
    pub is_open: bool,
    /// Whether `rwDEVICESYSTEMSTART` has succeeded.
    pub is_started: bool,
    /// Selected video mode index.
    pub current_mode: u32,
}

impl Default for RwDriverState {
    fn default() -> Self {
        Self::new()
    }
}

impl RwDriverState {
    /// Creates a new [`RwDriverState`] initialized with RenderWare 3.6 defaults.
    pub fn new() -> Self {
        let mut render_states = [0u32; 32];
        render_states[RwRenderState::ZTESTENABLE as usize] = 1;
        render_states[RwRenderState::ZWRITEENABLE as usize] = 1;
        render_states[RwRenderState::SRCBLEND as usize] = RwBlendFunction::SRCALPHA;
        render_states[RwRenderState::DESTBLEND as usize] = RwBlendFunction::INVSRCALPHA;
        render_states[RwRenderState::CULLMODE as usize] = RwCullMode::CULLBACK;
        render_states[RwRenderState::ALPHATESTFUNCTION as usize] = RwAlphaTestFunction::ALWAYS;
        render_states[RwRenderState::ZBUFFERTESTFUNCTION as usize] = RwAlphaTestFunction::LESSEQUAL;

        Self {
            render_states,
            device_va: 0,
            standards_va: 0,
            standard_thunks: [0u32; NUM_STANDARD_FUNCTIONS],
            screen_width: DEFAULT_SCREEN_WIDTH,
            screen_height: DEFAULT_SCREEN_HEIGHT,
            is_open: false,
            is_started: false,
            current_mode: 0,
        }
    }
}

/// Registers all core `rw::driver_xbox::*` symbolic shims into `table` and
/// allocates the 29 synthetic standard callback thunks into `state`.
pub fn register_core(table: &mut DispatchTable, state: Arc<Mutex<RwDriverState>>) {
    xbdevice::register_device(table, Arc::clone(&state));
    xbrendst::register_render_state(table, Arc::clone(&state));
    osintf::register_osintf(table);
    xbmemory::register_memory(table);

    let mut guard = state.lock().expect("RwDriverState mutex poisoned");
    for (idx, slot) in guard.standard_thunks.iter_mut().enumerate() {
        if *slot == 0 {
            *slot = table.alloc_synthetic_thunk(format!("rw::driver_xbox::std_{idx}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_platform::gpu::{BlendFactor, CompareOp, CullMode, PrimitiveTopology};
    use b3_runtime::{Abi, CpuContext, GuestMemory, SymbolDef, SymbolManifest, DefaultMode};

    fn invoke_cdecl(
        table: &DispatchTable,
        ctx: &mut CpuContext,
        mem: &GuestMemory,
        target_va: u32,
        args: &[u32],
    ) -> u32 {
        table
            .call_guest(ctx, mem, Abi::Cdecl, target_va, args)
            .expect("cdecl shim call succeeded")
    }

    #[test]
    fn rw_xbox_device_populates_standard_table_and_roundtrips_render_states() {
        let mem = GuestMemory::new();
        let mut table = DispatchTable::new();
        let state = Arc::new(Mutex::new(RwDriverState::new()));
        register_core(&mut table, Arc::clone(&state));

        let dev_sys_va = 0x0040_0000;
        let rs_set_va = 0x0040_0010;
        let rs_get_va = 0x0040_0020;

        let manifest = SymbolManifest {
            symbols: vec![
                SymbolDef {
                    key: "rw::driver_xbox::_rwXboxDeviceSystem".into(),
                    va: dev_sys_va,
                    size: 0x10,
                    module: "rwcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
                SymbolDef {
                    key: "rw::driver_xbox::RwRenderStateSet".into(),
                    va: rs_set_va,
                    size: 0x10,
                    module: "rwcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
                SymbolDef {
                    key: "rw::driver_xbox::RwRenderStateGet".into(),
                    va: rs_get_va,
                    size: 0x10,
                    module: "rwcore".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
            ],
        };
        table.bind_manifest(&manifest);

        let mut ctx = CpuContext::new(0x0010_0000, 0x0030_0000);

        // OPEN & START
        assert_eq!(
            invoke_cdecl(&table, &mut ctx, &mem, dev_sys_va, &[RW_DEVICE_SYSTEM_OPEN, 0, 0, 0]),
            1
        );
        assert_eq!(
            invoke_cdecl(&table, &mut ctx, &mem, dev_sys_va, &[RW_DEVICE_SYSTEM_START, 0, 0, 0]),
            1
        );
        assert_eq!(
            invoke_cdecl(
                &table,
                &mut ctx,
                &mem,
                dev_sys_va,
                &[RW_DEVICE_SYSTEM_FINALIZESTART, 0, 0, 0]
            ),
            1
        );

        // REGISTER checks guest-RAM RwDevice layout: zBufferNear = 0.0 at +0x04, zBufferFar = 1.0 at +0x08.
        let device_va = 0x0020_0000;
        assert_eq!(
            invoke_cdecl(
                &table,
                &mut ctx,
                &mem,
                dev_sys_va,
                &[RW_DEVICE_SYSTEM_REGISTER, device_va, 0, 0]
            ),
            1
        );
        assert_eq!(
            mem.read_f32(device_va + RW_DEVICE_ZBUFFER_NEAR_OFFSET)
                .unwrap(),
            0.0
        );
        assert_eq!(
            mem.read_f32(device_va + RW_DEVICE_ZBUFFER_FAR_OFFSET)
                .unwrap(),
            1.0
        );

        // GETNUMMODES / GETMODEINFO / USEMODE
        let num_modes_va = 0x0020_0100;
        let mode_info_va = 0x0020_0120;
        assert_eq!(
            invoke_cdecl(
                &table,
                &mut ctx,
                &mem,
                dev_sys_va,
                &[RW_DEVICE_SYSTEM_GETNUMMODES, num_modes_va, 0, 0]
            ),
            1
        );
        assert_eq!(mem.read_u32(num_modes_va).unwrap(), 1);
        assert_eq!(
            invoke_cdecl(
                &table,
                &mut ctx,
                &mem,
                dev_sys_va,
                &[RW_DEVICE_SYSTEM_GETMODEINFO, mode_info_va, 0, 0]
            ),
            1
        );
        assert_eq!(mem.read_u32(mode_info_va).unwrap(), DEFAULT_SCREEN_WIDTH);
        assert_eq!(
            mem.read_u32(mode_info_va + 4).unwrap(),
            DEFAULT_SCREEN_HEIGHT
        );
        assert_eq!(
            invoke_cdecl(
                &table,
                &mut ctx,
                &mem,
                dev_sys_va,
                &[RW_DEVICE_SYSTEM_USEMODE, 0, 0, 0]
            ),
            1
        );

        // STANDARDS writes all 29 synthetic thunk VAs into guest RAM.
        let standards_va = 0x0020_0200;
        assert_eq!(
            invoke_cdecl(
                &table,
                &mut ctx,
                &mem,
                dev_sys_va,
                &[
                    RW_DEVICE_SYSTEM_STANDARDS,
                    standards_va,
                    0,
                    NUM_STANDARD_FUNCTIONS as u32
                ]
            ),
            1
        );
        let expected_thunks = state.lock().unwrap().standard_thunks;
        for (i, &expected_va) in expected_thunks.iter().enumerate() {
            assert_ne!(expected_va, 0, "thunk {i} must be non-zero");
            let actual_va = mem.read_u32(standards_va + (i as u32) * 4).unwrap();
            assert_eq!(actual_va, expected_va, "thunk {i} mismatch in guest RAM");
        }
        assert_eq!(state.lock().unwrap().standards_va, standards_va);
        assert_eq!(state.lock().unwrap().device_va, device_va);

        // Round-trip all 30 render states via RwRenderStateSet / RwRenderStateGet.
        let out_val_va = 0x0020_0400;
        for rs in 1..=30u32 {
            let expected = 0x100 + rs;
            assert_eq!(
                invoke_cdecl(&table, &mut ctx, &mem, rs_set_va, &[rs, expected]),
                1,
                "RwRenderStateSet failed for state {rs}"
            );
            mem.write_u32(out_val_va, 0).unwrap();
            assert_eq!(
                invoke_cdecl(&table, &mut ctx, &mem, rs_get_va, &[rs, out_val_va]),
                1,
                "RwRenderStateGet failed for state {rs}"
            );
            assert_eq!(
                mem.read_u32(out_val_va).unwrap(),
                expected,
                "RwRenderState round-trip mismatch for state {rs}"
            );
        }

        // Verify translation to RenderStateKey.
        invoke_cdecl(
            &table,
            &mut ctx,
            &mem,
            rs_set_va,
            &[RwRenderState::CULLMODE, RwCullMode::CULLFRONT],
        );
        invoke_cdecl(
            &table,
            &mut ctx,
            &mem,
            rs_set_va,
            &[RwRenderState::ZTESTENABLE, 1],
        );
        invoke_cdecl(
            &table,
            &mut ctx,
            &mem,
            rs_set_va,
            &[RwRenderState::ZWRITEENABLE, 0],
        );
        invoke_cdecl(
            &table,
            &mut ctx,
            &mem,
            rs_set_va,
            &[
                RwRenderState::ZBUFFERTESTFUNCTION,
                RwAlphaTestFunction::LESS,
            ],
        );
        invoke_cdecl(
            &table,
            &mut ctx,
            &mem,
            rs_set_va,
            &[RwRenderState::VERTEXALPHAENABLE, 1],
        );
        invoke_cdecl(
            &table,
            &mut ctx,
            &mem,
            rs_set_va,
            &[RwRenderState::SRCBLEND, RwBlendFunction::SRCALPHA],
        );
        invoke_cdecl(
            &table,
            &mut ctx,
            &mem,
            rs_set_va,
            &[RwRenderState::DESTBLEND, RwBlendFunction::INVSRCALPHA],
        );

        let key = state
            .lock()
            .unwrap()
            .to_render_state_key(PrimitiveTopology::TriangleList);
        assert_eq!(key.cull, CullMode::Front);
        assert!(key.depth_test);
        assert!(!key.depth_write);
        assert_eq!(key.depth_op, CompareOp::Less);
        assert!(key.blend_enabled);
        assert_eq!(key.src_blend, BlendFactor::SrcAlpha);
        assert_eq!(key.dst_blend, BlendFactor::OneMinusSrcAlpha);
        assert_eq!(key.topology, PrimitiveTopology::TriangleList);

        // INITIATESTOP / STOP / CLOSE
        assert_eq!(
            invoke_cdecl(
                &table,
                &mut ctx,
                &mem,
                dev_sys_va,
                &[RW_DEVICE_SYSTEM_INITIATESTOP, 0, 0, 0]
            ),
            1
        );
        assert_eq!(
            invoke_cdecl(&table, &mut ctx, &mem, dev_sys_va, &[RW_DEVICE_SYSTEM_STOP, 0, 0, 0]),
            1
        );
        assert_eq!(
            invoke_cdecl(&table, &mut ctx, &mem, dev_sys_va, &[RW_DEVICE_SYSTEM_CLOSE, 0, 0, 0]),
            1
        );
        assert!(!state.lock().unwrap().is_open);
        assert!(!state.lock().unwrap().is_started);
    }
}
