//! Portable RenderWare 3.6 core engine shims (`b3_rw_shim::core`).

use std::sync::{Arc, Mutex};

use b3_runtime::DispatchTable;

pub mod babbox;
pub mod bacamera;
pub mod badevice;
pub mod baframe;
pub mod baimage;
pub mod baraster;
pub mod batextur;

pub use babbox::{RW_BBOX_SIZE, RwBBox, read_rw_bbox, read_rw_v3d, write_rw_bbox};
pub use bacamera::{
    RW_SPHERE_BOUNDARY, RW_SPHERE_INSIDE, RW_SPHERE_OUTSIDE, RwCameraRecord, RwCameraState,
    RwFrustumPlane, build_rw_perspective, compute_frustum_planes, frustum_test_sphere,
};
pub use badevice::{RW_ENGINE_VERSION, RwEnginePhase, RwEngineState};
pub use baframe::{
    RW_COMBINE_POSTCONCAT, RW_COMBINE_PRECONCAT, RW_COMBINE_REPLACE, RW_FRAME_LTM_OFFSET,
    RW_FRAME_MODELLING_OFFSET, RW_MATRIX_FLAGS_OFFSET, RwFrameNode, RwFrameState, combine_matrix,
    read_rw_matrix, write_rw_matrix_preserving_flags,
};
pub use baimage::{RwImageRecord, RwImageState};
pub use baraster::{RwRasterRecord, RwRasterState};
pub use batextur::{RwTexDictionaryRecord, RwTextureRecord, RwTextureState};

/// Aggregated shared state for all portable RenderWare 3.6 core subsystems.
#[derive(Clone, Default)]
pub struct RwCoreState {
    pub engine: Arc<Mutex<RwEngineState>>,
    pub frames: Arc<Mutex<RwFrameState>>,
    pub cameras: Arc<Mutex<RwCameraState>>,
    pub rasters: Arc<Mutex<RwRasterState>>,
    pub textures: Arc<Mutex<RwTextureState>>,
    pub images: Arc<Mutex<RwImageState>>,
}

impl RwCoreState {
    /// Creates a fresh [`RwCoreState`] with default subsystem tables.
    pub fn new() -> Self {
        Self::default()
    }
}

/// Registers all portable `rw::core::*` symbolic shims into `table` using `state`.
pub fn register_all_with_state(table: &mut DispatchTable, state: &RwCoreState) {
    badevice::register(table, Arc::clone(&state.engine));
    baframe::register(table, Arc::clone(&state.frames));
    bacamera::register(table, Arc::clone(&state.cameras), Arc::clone(&state.frames));
    baraster::register(table, Arc::clone(&state.rasters));
    batextur::register(table, Arc::clone(&state.textures));
    baimage::register(table, Arc::clone(&state.images));
    babbox::register(table);
}

/// Registers all portable `rw::core::*` symbolic shims into `table` with fresh default state.
pub fn register_all(table: &mut DispatchTable) {
    let state = RwCoreState::new();
    register_all_with_state(table, &state);
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::{Abi, CpuContext, DefaultMode, GuestMemory, SymbolDef, SymbolManifest};
    use glam::Vec3;

    fn bind_sym(table: &mut DispatchTable, key: &str, va: u32) {
        table.bind_manifest(&SymbolManifest {
            symbols: vec![SymbolDef {
                key: key.into(),
                va,
                size: 0x10,
                module: "rwcore".into(),
                abi: Abi::Cdecl,
                default_mode: DefaultMode::NativeRust,
            }],
        });
    }

    #[test]
    fn rw_frame_hierarchy_propagates_ltm_lazily_and_frustum_culls_spheres() {
        let mem = GuestMemory::new();
        let mut table = DispatchTable::new();
        let state = RwCoreState::new();
        register_all_with_state(&mut table, &state);

        // Bind core frame & camera symbols for dispatch testing.
        let frame_create_va = 0x0042_0000;
        let frame_add_child_va = 0x0042_0010;
        let frame_translate_va = 0x0042_0020;
        let frame_get_ltm_va = 0x0042_0030;
        let frame_update_va = 0x0042_0040;
        let cam_create_va = 0x0042_0050;
        let cam_begin_va = 0x0042_0060;
        let cam_frustum_va = 0x0042_0070;

        bind_sym(&mut table, "rw::core::RwFrameCreate", frame_create_va);
        bind_sym(&mut table, "rw::core::RwFrameAddChild", frame_add_child_va);
        bind_sym(&mut table, "rw::core::RwFrameTranslate", frame_translate_va);
        bind_sym(&mut table, "rw::core::RwFrameGetLTM", frame_get_ltm_va);
        bind_sym(&mut table, "rw::core::RwFrameUpdateObjects", frame_update_va);
        bind_sym(&mut table, "rw::core::RwCameraCreate", cam_create_va);
        bind_sym(&mut table, "rw::core::RwCameraBeginUpdate", cam_begin_va);
        bind_sym(&mut table, "rw::core::RwCameraFrustumTestSphere", cam_frustum_va);

        let mut ctx = CpuContext::new(0x0010_0000, 0x0030_0000);

        // Create parent and child frames.
        let parent = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, frame_create_va, &[])
            .unwrap();
        let child = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, frame_create_va, &[])
            .unwrap();

        // Plant sentinel flags at +0x0C in both modelling and LTM matrices.
        let sentinel_flags = 0x0002_0003u32;
        mem.write_u32(
            parent + RW_FRAME_MODELLING_OFFSET + RW_MATRIX_FLAGS_OFFSET,
            sentinel_flags,
        )
        .unwrap();
        mem.write_u32(
            parent + RW_FRAME_LTM_OFFSET + RW_MATRIX_FLAGS_OFFSET,
            sentinel_flags,
        )
        .unwrap();

        // Attach child to parent.
        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, frame_add_child_va, &[parent, child])
                .unwrap(),
            parent
        );

        // Write translation vectors in guest RAM.
        let parent_t_va = 0x0022_0000;
        let child_t_va = 0x0022_0020;
        mem.write_f32(parent_t_va, 10.0).unwrap();
        mem.write_f32(parent_t_va + 4, 2.0).unwrap();
        mem.write_f32(parent_t_va + 8, 5.0).unwrap();
        mem.write_f32(child_t_va, 1.0).unwrap();
        mem.write_f32(child_t_va + 4, 3.0).unwrap();
        mem.write_f32(child_t_va + 8, -2.0).unwrap();

        // Translate parent and child.
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Cdecl,
                frame_translate_va,
                &[parent, parent_t_va, RW_COMBINE_POSTCONCAT],
            )
            .unwrap();
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Cdecl,
                frame_translate_va,
                &[child, child_t_va, RW_COMBINE_POSTCONCAT],
            )
            .unwrap();

        // Verify laziness: child is marked dirty and its cached LTM has NOT been recomputed yet.
        {
            let frames = state.frames.lock().unwrap();
            assert_eq!(frames.is_dirty(parent), Some(true));
            assert_eq!(frames.is_dirty(child), Some(true));
            let cached_child = frames.get_ltm_cached(child).unwrap();
            assert_eq!(cached_child.w_axis.truncate(), Vec3::ZERO);
        }

        // Verify flags at +0x0C were preserved when mirroring parent modelling/LTM matrices.
        assert_eq!(
            mem.read_u32(parent + RW_FRAME_MODELLING_OFFSET + RW_MATRIX_FLAGS_OFFSET)
                .unwrap(),
            sentinel_flags
        );
        assert_eq!(
            mem.read_u32(parent + RW_FRAME_LTM_OFFSET + RW_MATRIX_FLAGS_OFFSET)
                .unwrap(),
            sentinel_flags
        );

        // Calling RwFrameGetLTM(child) triggers lazy recomputation down the chain.
        let child_ltm_va = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, frame_get_ltm_va, &[child])
            .unwrap();
        assert_eq!(child_ltm_va, child + RW_FRAME_LTM_OFFSET);

        let mirrored_child_ltm = read_rw_matrix(&mem, child_ltm_va).unwrap();
        assert_eq!(mirrored_child_ltm.w_axis.truncate(), Vec3::new(11.0, 5.0, 3.0));
        assert_eq!(state.frames.lock().unwrap().is_dirty(child), Some(false));

        // Mutating parent again marks child dirty without recomputing until update/get_ltm.
        mem.write_f32(parent_t_va, 20.0).unwrap();
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Cdecl,
                frame_translate_va,
                &[parent, parent_t_va, RW_COMBINE_POSTCONCAT],
            )
            .unwrap();
        assert_eq!(state.frames.lock().unwrap().is_dirty(child), Some(true));
        assert_eq!(
            state
                .frames
                .lock()
                .unwrap()
                .get_ltm_cached(child)
                .unwrap()
                .w_axis
                .truncate(),
            Vec3::new(11.0, 5.0, 3.0)
        );

        table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, frame_update_va, &[parent])
            .unwrap();
        assert_eq!(state.frames.lock().unwrap().is_dirty(child), Some(false));
        assert_eq!(
            read_rw_matrix(&mem, child + RW_FRAME_LTM_OFFSET)
                .unwrap()
                .w_axis
                .truncate(),
            Vec3::new(31.0, 7.0, 8.0)
        );

        // Camera frustum sphere culling checks (default camera at origin looking down +Z).
        let cam = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, cam_create_va, &[])
            .unwrap();
        table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, cam_begin_va, &[cam])
            .unwrap();

        let sphere_va = 0x0022_0100;
        let test_sphere = |ctx: &mut CpuContext, cx: f32, cy: f32, cz: f32, r: f32| -> u32 {
            mem.write_f32(sphere_va, cx).unwrap();
            mem.write_f32(sphere_va + 4, cy).unwrap();
            mem.write_f32(sphere_va + 8, cz).unwrap();
            mem.write_f32(sphere_va + 12, r).unwrap();
            table
                .call_guest(ctx, &mem, Abi::Cdecl, cam_frustum_va, &[cam, sphere_va])
                .unwrap()
        };

        // Deep inside frustum along +Z.
        assert_eq!(test_sphere(&mut ctx, 0.0, 0.0, 10.0, 1.0), RW_SPHERE_INSIDE);
        // Behind camera (outside near plane).
        assert_eq!(test_sphere(&mut ctx, 0.0, 0.0, -5.0, 1.0), RW_SPHERE_OUTSIDE);
        // Far to the side (outside right plane).
        assert_eq!(test_sphere(&mut ctx, 50.0, 0.0, 10.0, 1.0), RW_SPHERE_OUTSIDE);
        // Straddling the near plane (boundary).
        assert_eq!(test_sphere(&mut ctx, 0.0, 0.0, 0.1, 1.0), RW_SPHERE_BOUNDARY);
    }
}
