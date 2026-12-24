//! Portable RenderWare 3.6 `RwCamera` state, frustum extraction, and sphere culling (`bacamera`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};
use glam::{Mat4, Vec3, Vec4};

use super::baframe::RwFrameState;

/// `RwFrustumTestResult`: sphere is completely outside the frustum.
pub const RW_SPHERE_OUTSIDE: u32 = 0;
/// `RwFrustumTestResult`: sphere intersects at least one frustum plane.
pub const RW_SPHERE_BOUNDARY: u32 = 1;
/// `RwFrustumTestResult`: sphere is completely inside all six frustum planes.
pub const RW_SPHERE_INSIDE: u32 = 2;

/// Base synthetic guest VA for host-allocated `RwCamera` handles.
pub const CAMERA_ALLOC_BASE: u32 = 0x0520_0000;
const CAMERA_ALLOC_STRIDE: u32 = 0x100;

/// Single normalized frustum clip plane (`normal.dot(p) + distance >= 0` means inside).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RwFrustumPlane {
    pub normal: Vec3,
    pub distance: f32,
}

impl RwFrustumPlane {
    /// Normalizes a raw plane equation `(a, b, c, d)` into a unit-normal [`RwFrustumPlane`].
    pub fn from_vec4(v: Vec4) -> Self {
        let raw = Vec3::new(v.x, v.y, v.z);
        let len = raw.length();
        if len > 0.0 {
            Self {
                normal: raw / len,
                distance: v.w / len,
            }
        } else {
            Self::default()
        }
    }

    /// Returns the signed distance from `point` to this plane (positive = inside half-space).
    #[inline]
    pub fn signed_distance(&self, point: Vec3) -> f32 {
        self.normal.dot(point) + self.distance
    }
}

/// Extracts six normalized inward-pointing frustum planes `[left, right, bottom, top, near, far]`
/// from a column-major view-projection matrix using Direct3D/Xbox clip-space depth `z in [0, 1]`.
pub fn compute_frustum_planes(view_proj: Mat4) -> [RwFrustumPlane; 6] {
    let row0 = view_proj.row(0);
    let row1 = view_proj.row(1);
    let row2 = view_proj.row(2);
    let row3 = view_proj.row(3);

    [
        RwFrustumPlane::from_vec4(row3 + row0), // left
        RwFrustumPlane::from_vec4(row3 - row0), // right
        RwFrustumPlane::from_vec4(row3 + row1), // bottom
        RwFrustumPlane::from_vec4(row3 - row1), // top
        RwFrustumPlane::from_vec4(row2),        // near (z >= 0)
        RwFrustumPlane::from_vec4(row3 - row2), // far  (z <= w)
    ]
}

/// Tests a bounding sphere `(center, radius)` against six normalized frustum planes.
/// Returns `RW_SPHERE_OUTSIDE (0)`, `RW_SPHERE_BOUNDARY (1)`, or `RW_SPHERE_INSIDE (2)`.
pub fn frustum_test_sphere(planes: &[RwFrustumPlane; 6], center: Vec3, radius: f32) -> u32 {
    let mut intersects = false;
    for plane in planes {
        let d = plane.signed_distance(center);
        if d < -radius {
            return RW_SPHERE_OUTSIDE;
        }
        if d < radius {
            intersects = true;
        }
    }
    if intersects {
        RW_SPHERE_BOUNDARY
    } else {
        RW_SPHERE_INSIDE
    }
}

/// Builds a perspective projection matrix for a RenderWare camera (`+Z` forward, `z in [0, 1]`).
pub fn build_rw_perspective(view_window: [f32; 2], near: f32, far: f32) -> Mat4 {
    let vw = view_window[0].max(1e-5);
    let vh = view_window[1].max(1e-5);
    let range = (far - near).max(1e-5);

    let sx = 1.0 / vw;
    let sy = 1.0 / vh;
    let sz = far / range;
    let tz = -(near * far) / range;

    Mat4::from_cols_array(&[
        sx, 0.0, 0.0, 0.0, // col 0
        0.0, sy, 0.0, 0.0, // col 1
        0.0, 0.0, sz, 1.0, // col 2 (+Z maps into w)
        0.0, 0.0, tz, 0.0, // col 3
    ])
}

/// Host-side record for a RenderWare `RwCamera`.
#[derive(Clone, Debug)]
pub struct RwCameraRecord {
    pub va: u32,
    pub frame_va: u32,
    pub raster_va: u32,
    pub zbuffer_va: u32,
    pub view_window: [f32; 2],
    pub near_clip: f32,
    pub far_clip: f32,
    pub view_matrix: Mat4,
    pub proj_matrix: Mat4,
    pub view_proj: Mat4,
    pub frustum_planes: [RwFrustumPlane; 6],
}

impl RwCameraRecord {
    /// Creates a new camera record with standard defaults.
    pub fn new(va: u32) -> Self {
        let view_window = [0.5, 0.5];
        let near_clip = 0.1;
        let far_clip = 1000.0;
        let proj_matrix = build_rw_perspective(view_window, near_clip, far_clip);
        let view_matrix = Mat4::IDENTITY;
        let view_proj = proj_matrix * view_matrix;
        let frustum_planes = compute_frustum_planes(view_proj);
        Self {
            va,
            frame_va: 0,
            raster_va: 0,
            zbuffer_va: 0,
            view_window,
            near_clip,
            far_clip,
            view_matrix,
            proj_matrix,
            view_proj,
            frustum_planes,
        }
    }

    /// Recomputes `proj_matrix`, `view_proj`, and `frustum_planes` from current camera state.
    pub fn update_frustum(&mut self, camera_ltm: Mat4) {
        self.view_matrix = camera_ltm.inverse();
        self.proj_matrix = build_rw_perspective(self.view_window, self.near_clip, self.far_clip);
        self.view_proj = self.proj_matrix * self.view_matrix;
        self.frustum_planes = compute_frustum_planes(self.view_proj);
    }
}

/// Host-side table tracking active [`RwCameraRecord`] instances.
#[derive(Clone, Debug)]
pub struct RwCameraState {
    cameras: HashMap<u32, RwCameraRecord>,
    pub active_camera_va: u32,
    pub frame_count: u64,
    alloc_cursor: u32,
}

impl Default for RwCameraState {
    fn default() -> Self {
        Self::new()
    }
}

impl RwCameraState {
    /// Creates an empty [`RwCameraState`].
    pub fn new() -> Self {
        Self {
            cameras: HashMap::new(),
            active_camera_va: 0,
            frame_count: 0,
            alloc_cursor: CAMERA_ALLOC_BASE,
        }
    }

    fn alloc_va(&mut self) -> u32 {
        let va = self.alloc_cursor;
        self.alloc_cursor = self.alloc_cursor.wrapping_add(CAMERA_ALLOC_STRIDE);
        va
    }

    /// Creates a new camera record and returns its synthetic VA.
    pub fn create(&mut self) -> u32 {
        let va = self.alloc_va();
        self.cameras.insert(va, RwCameraRecord::new(va));
        va
    }

    /// Destroys a camera record by VA.
    pub fn destroy(&mut self, va: u32) -> bool {
        if self.active_camera_va == va {
            self.active_camera_va = 0;
        }
        self.cameras.remove(&va).is_some()
    }

    /// Returns an immutable reference to a camera record.
    pub fn get(&self, va: u32) -> Option<&RwCameraRecord> {
        self.cameras.get(&va)
    }

    /// Returns a mutable reference to a camera record.
    pub fn get_mut(&mut self, va: u32) -> Option<&mut RwCameraRecord> {
        self.cameras.get_mut(&va)
    }
}

/// Registers portable RenderWare `RwCamera` shims into `table`.
pub fn register(
    table: &mut DispatchTable,
    state: Arc<Mutex<RwCameraState>>,
    frames: Arc<Mutex<RwFrameState>>,
) {
    // RwCameraCreate() -> RwCamera*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwCameraCreate",
        Arc::new(move |ctx, mem, _table| {
            let va = s.lock().expect("RwCameraState mutex poisoned").create();
            return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            Ok(())
        }),
    );

    // RwCameraDestroy(camera) -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwCameraDestroy",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let ok = s.lock().expect("RwCameraState mutex poisoned").destroy(va);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwCameraBeginUpdate(camera) -> RwCamera*
    let s = Arc::clone(&state);
    let f = Arc::clone(&frames);
    table.register_native_symbol(
        "rw::core::RwCameraBeginUpdate",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let mut cam_guard = s.lock().expect("RwCameraState mutex poisoned");
            if let Some(cam) = cam_guard.get_mut(va) {
                let ltm = if cam.frame_va != 0 {
                    f.lock()
                        .expect("RwFrameState mutex poisoned")
                        .get_ltm(cam.frame_va)
                        .unwrap_or(Mat4::IDENTITY)
                } else {
                    Mat4::IDENTITY
                };
                cam.update_frustum(ltm);
                cam_guard.active_camera_va = va;
                return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            } else {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
            }
            Ok(())
        }),
    );

    // RwCameraEndUpdate(camera) -> RwCamera*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwCameraEndUpdate",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let mut cam_guard = s.lock().expect("RwCameraState mutex poisoned");
            if cam_guard.active_camera_va == va {
                cam_guard.active_camera_va = 0;
            }
            cam_guard.frame_count = cam_guard.frame_count.saturating_add(1);
            return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            Ok(())
        }),
    );

    // RwCameraSetViewWindow(camera, viewWindow*) -> RwCamera*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwCameraSetViewWindow",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let vw_va = read_stack_arg(ctx, mem, 1)?;
            if va == 0 || vw_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }
            let vx = mem.read_f32(vw_va)?;
            let vy = mem.read_f32(vw_va.wrapping_add(0x04))?;
            let mut cam_guard = s.lock().expect("RwCameraState mutex poisoned");
            let ret = if let Some(cam) = cam_guard.get_mut(va) {
                cam.view_window = [vx, vy];
                let ltm = cam.view_matrix.inverse();
                cam.update_frustum(ltm);
                va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwCameraSetNearClipPlane(camera, nearClip_bits) -> RwCamera*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwCameraSetNearClipPlane",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let near_clip = f32::from_bits(read_stack_arg(ctx, mem, 1)?);
            let mut cam_guard = s.lock().expect("RwCameraState mutex poisoned");
            let ret = if let Some(cam) = cam_guard.get_mut(va) {
                cam.near_clip = near_clip;
                let ltm = cam.view_matrix.inverse();
                cam.update_frustum(ltm);
                va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwCameraSetFarClipPlane(camera, farClip_bits) -> RwCamera*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwCameraSetFarClipPlane",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let far_clip = f32::from_bits(read_stack_arg(ctx, mem, 1)?);
            let mut cam_guard = s.lock().expect("RwCameraState mutex poisoned");
            let ret = if let Some(cam) = cam_guard.get_mut(va) {
                cam.far_clip = far_clip;
                let ltm = cam.view_matrix.inverse();
                cam.update_frustum(ltm);
                va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwCameraSetFrame(camera, frame) -> RwCamera*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwCameraSetFrame",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let frame_va = read_stack_arg(ctx, mem, 1)?;
            let mut cam_guard = s.lock().expect("RwCameraState mutex poisoned");
            let ret = if let Some(cam) = cam_guard.get_mut(va) {
                cam.frame_va = frame_va;
                va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwCameraSetRaster(camera, raster) -> RwCamera*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwCameraSetRaster",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let raster_va = read_stack_arg(ctx, mem, 1)?;
            let mut cam_guard = s.lock().expect("RwCameraState mutex poisoned");
            let ret = if let Some(cam) = cam_guard.get_mut(va) {
                cam.raster_va = raster_va;
                va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwCameraSetZRaster(camera, zraster) -> RwCamera*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwCameraSetZRaster",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let zraster_va = read_stack_arg(ctx, mem, 1)?;
            let mut cam_guard = s.lock().expect("RwCameraState mutex poisoned");
            let ret = if let Some(cam) = cam_guard.get_mut(va) {
                cam.zbuffer_va = zraster_va;
                va
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwCameraFrustumTestSphere(camera, sphere*) -> RwFrustumTestResult
    table.register_native_symbol(
        "rw::core::RwCameraFrustumTestSphere",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let sphere_va = read_stack_arg(ctx, mem, 1)?;
            if va == 0 || sphere_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, RW_SPHERE_OUTSIDE)?;
                return Ok(());
            }
            let cx = mem.read_f32(sphere_va)?;
            let cy = mem.read_f32(sphere_va.wrapping_add(0x04))?;
            let cz = mem.read_f32(sphere_va.wrapping_add(0x08))?;
            let radius = mem.read_f32(sphere_va.wrapping_add(0x0C))?;
            let center = Vec3::new(cx, cy, cz);

            let res = state
                .lock()
                .expect("RwCameraState mutex poisoned")
                .get(va)
                .map_or(RW_SPHERE_OUTSIDE, |cam| {
                    frustum_test_sphere(&cam.frustum_planes, center, radius)
                });
            return_with_abi(ctx, mem, Abi::Cdecl, res)?;
            Ok(())
        }),
    );
}
