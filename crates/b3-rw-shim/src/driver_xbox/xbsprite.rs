//! RenderWare 3.6 Xbox 2D sprite quad submission helper.

use b3_gpu_bridge::encoder::{GpuBridge, Im2dVertex, RenderStateKey, XboxPrimitiveType};
use b3_platform::gpu::{GpuDevice, TextureId};

/// Screen-space textured or colored sprite quad specification.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpriteQuad {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub z: f32,
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    pub color: u32,
}

impl SpriteQuad {
    /// Creates a full-UV (`[0, 1] x [0, 1]`) white-tinted sprite quad at `z = 0.0`.
    pub fn full_uv(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self {
            x0,
            y0,
            x1,
            y1,
            z: 0.0,
            u0: 0.0,
            v0: 0.0,
            u1: 1.0,
            v1: 1.0,
            color: 0xFFFF_FFFF,
        }
    }
}

/// Expands a [`SpriteQuad`] into 4 screen-space [`Im2dVertex`] corners (CW from top-left).
pub fn build_sprite_quad_vertices(quad: &SpriteQuad) -> [Im2dVertex; 4] {
    [
        Im2dVertex {
            x: quad.x0,
            y: quad.y0,
            z: quad.z,
            rhw: 1.0,
            color: quad.color,
            u: quad.u0,
            v: quad.v0,
        },
        Im2dVertex {
            x: quad.x1,
            y: quad.y0,
            z: quad.z,
            rhw: 1.0,
            color: quad.color,
            u: quad.u1,
            v: quad.v0,
        },
        Im2dVertex {
            x: quad.x1,
            y: quad.y1,
            z: quad.z,
            rhw: 1.0,
            color: quad.color,
            u: quad.u1,
            v: quad.v1,
        },
        Im2dVertex {
            x: quad.x0,
            y: quad.y1,
            z: quad.z,
            rhw: 1.0,
            color: quad.color,
            u: quad.u0,
            v: quad.v1,
        },
    ]
}

/// Draws a screen-space sprite quad via [`GpuBridge::submit_im2d`].
pub fn draw_sprite_quad(
    bridge: &mut GpuBridge,
    gpu: &mut dyn GpuDevice,
    quad: &SpriteQuad,
    texture: Option<TextureId>,
    state: &RenderStateKey,
) {
    let verts = build_sprite_quad_vertices(quad);
    let indices = [0u16, 1, 2, 0, 2, 3];
    bridge.submit_im2d(
        gpu,
        XboxPrimitiveType::TriangleList,
        &verts,
        Some(&indices),
        texture,
        state,
    );
}
