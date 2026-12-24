//! RenderWare 3.6 Xbox rendering pipeline shims (`b3_rw_shim::pipe_xbox`).

use std::sync::{Arc, Mutex};

use b3_gpu_bridge::encoder::{GpuBridge, RenderStateKey};
use b3_platform::GpuDevice;
use b3_runtime::DispatchTable;
use glam::Mat4;

pub mod atomic_all_in_one;
pub mod im3d;
pub mod lights;
pub mod native_world;
pub mod pixelshader;
pub mod vtxfmt;
pub mod world_sector_all_in_one;

pub use im3d::{IM3D_FRAGMENT_WGSL, IM3D_VERTEX_WGSL, map_rw_primitive_type};
pub use vtxfmt::{
    RW_IM3D_VERTEX_SIZE, RwIm3DVertexGuest, im3d_vertex_layout, pack_im3d_vertex_bytes,
    read_im3d_vertices, read_rw_matrix_as_mat4, write_im3d_vertices,
};

/// Shared runtime context for RenderWare 3.6 Xbox pipeline node shims.
pub struct PipeXboxContext {
    /// Stateful GPU draw encoder and cache bridge.
    pub bridge: Arc<Mutex<GpuBridge>>,
    /// Active backend GPU device.
    pub gpu: Arc<Mutex<dyn GpuDevice + Send>>,
    /// Active view-projection matrix combined with each draw's local-to-world matrix.
    pub view_proj: Mutex<Mat4>,
    /// Default raster/depth/blend state used for immediate-mode 3D draws.
    pub default_state: RenderStateKey,
}

impl PipeXboxContext {
    /// Creates a new [`PipeXboxContext`] with identity view-projection matrix.
    pub fn new(
        bridge: Arc<Mutex<GpuBridge>>,
        gpu: Arc<Mutex<dyn GpuDevice + Send>>,
        default_state: RenderStateKey,
    ) -> Self {
        Self {
            bridge,
            gpu,
            view_proj: Mutex::new(Mat4::IDENTITY),
            default_state,
        }
    }

    /// Updates the active view-projection matrix.
    pub fn set_view_proj(&self, view_proj: Mat4) {
        *self.view_proj.lock().expect("view_proj mutex poisoned") = view_proj;
    }

    /// Returns a snapshot of the active view-projection matrix.
    pub fn view_proj(&self) -> Mat4 {
        *self.view_proj.lock().expect("view_proj mutex poisoned")
    }
}

/// Registers all implemented `rw::pipe_xbox::*` symbolic pipeline shims into `table`.
pub fn register_all(table: &mut DispatchTable, ctx: Arc<PipeXboxContext>) {
    im3d::register(table, Arc::clone(&ctx));
    atomic_all_in_one::register(table, Arc::clone(&ctx));
    world_sector_all_in_one::register(table, Arc::clone(&ctx));
}
