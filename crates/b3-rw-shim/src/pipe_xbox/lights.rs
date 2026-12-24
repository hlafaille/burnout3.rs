//! RenderWare 3.6 Xbox world light accumulation helpers.

use b3_runtime::{GuestMemory, MemFault};
use glam::Vec3;

/// Maximum number of directional lights read from a guest `RpWorld` descriptor.
pub const MAX_DIRECTIONAL_LIGHTS: usize = 8;

/// Byte stride of a single guest directional light entry (`dir: [f32; 3]`, `color: [f32; 3]`).
pub const GUEST_DIR_LIGHT_STRIDE: u32 = 24;

/// A single directional light extracted from guest `RpWorld` lighting state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionalLight {
    /// Normalized light direction vector in world space.
    pub dir: Vec3,
    /// Linear RGB light color intensity.
    pub color: [f32; 3],
}

/// Accumulated ambient and directional lights active for an atomic draw.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LightAccum {
    /// Accumulated RGB ambient irradiance.
    pub ambient: [f32; 3],
    /// Active directional lights in world space.
    pub directionals: Vec<DirectionalLight>,
}

/// Reads active ambient and directional lights from a guest `RpWorld` block at `world_va`.
///
/// Guest layout:
/// - `+0x00..+0x0C`: `ambient` RGB (`[f32; 3]`)
/// - `+0x0C`: `num_directionals` (`u32`, capped at [`MAX_DIRECTIONAL_LIGHTS`])
/// - `+0x10`: `dir_lights_va` (`u32`, pointer to contiguous 24-byte entries)
///
/// Each 24-byte directional light entry contains:
/// - `+0x00..+0x0C`: `dir` (`[f32; 3]`)
/// - `+0x0C..+0x18`: `color` (`[f32; 3]`)
///
/// Returns [`LightAccum::default`] when `world_va == 0`.
pub fn read_world_lights(mem: &GuestMemory, world_va: u32) -> Result<LightAccum, MemFault> {
    if world_va == 0 {
        return Ok(LightAccum::default());
    }

    let ambient = [
        mem.read_f32(world_va)?,
        mem.read_f32(world_va.wrapping_add(0x04))?,
        mem.read_f32(world_va.wrapping_add(0x08))?,
    ];

    let raw_count = mem.read_u32(world_va.wrapping_add(0x0C))? as usize;
    let count = raw_count.min(MAX_DIRECTIONAL_LIGHTS);
    let list_va = mem.read_u32(world_va.wrapping_add(0x10))?;

    let mut directionals = Vec::with_capacity(count);
    if list_va != 0 {
        for i in 0..count {
            let entry_va = list_va.wrapping_add((i as u32) * GUEST_DIR_LIGHT_STRIDE);
            let raw_dir = Vec3::new(
                mem.read_f32(entry_va)?,
                mem.read_f32(entry_va.wrapping_add(0x04))?,
                mem.read_f32(entry_va.wrapping_add(0x08))?,
            );
            let color = [
                mem.read_f32(entry_va.wrapping_add(0x0C))?,
                mem.read_f32(entry_va.wrapping_add(0x10))?,
                mem.read_f32(entry_va.wrapping_add(0x14))?,
            ];
            directionals.push(DirectionalLight {
                dir: raw_dir.normalize_or_zero(),
                color,
            });
        }
    }

    Ok(LightAccum {
        ambient,
        directionals,
    })
}
