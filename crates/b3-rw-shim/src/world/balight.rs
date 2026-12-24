//! RenderWare 3.6 `RpLight` creation, properties, and guest shims.

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

use super::WorldState;

/// RenderWare directional light type.
pub const RP_LIGHT_TYPE_DIRECTIONAL: u32 = 1;
/// RenderWare ambient light type.
pub const RP_LIGHT_TYPE_AMBIENT: u32 = 2;
/// RenderWare point light type.
pub const RP_LIGHT_TYPE_POINT: u32 = 0x80;
/// RenderWare hard spot light type.
pub const RP_LIGHT_TYPE_SPOT: u32 = 0x81;
/// RenderWare soft spot light type.
pub const RP_LIGHT_TYPE_SPOT_SOFT: u32 = 0x82;

/// Clean-room representation of a RenderWare `RpLight`.
#[derive(Clone, Debug, PartialEq)]
pub struct RpLight {
    /// Guest virtual address handle identifying this light.
    pub handle: u32,
    /// Light type (`RP_LIGHT_TYPE_*`).
    pub light_type: u32,
    /// Linear RGBA light color.
    pub color: [f32; 4],
    /// Falloff radius for positional lights.
    pub radius: f32,
    /// Light flags.
    pub flags: u32,
    /// Attached `RwFrame` guest VA, if any.
    pub frame_va: u32,
    /// Owning `RpWorld` guest VA, if added to a world.
    pub world_va: u32,
}

impl RpLight {
    /// Creates a new white light of `light_type` with unit radius.
    pub fn new(handle: u32, light_type: u32) -> Self {
        Self {
            handle,
            light_type,
            color: [1.0, 1.0, 1.0, 1.0],
            radius: 1.0,
            flags: 0,
            frame_va: 0,
            world_va: 0,
        }
    }

    /// Writes a compact guest-visible light stub.
    pub fn write_guest_stub(&self, mem: &GuestMemory) -> Result<(), MemFault> {
        let mut buf = [0u8; 36];
        buf[0..4].copy_from_slice(&self.light_type.to_le_bytes());
        buf[4..8].copy_from_slice(&self.radius.to_le_bytes());
        buf[8..12].copy_from_slice(&self.color[0].to_le_bytes());
        buf[12..16].copy_from_slice(&self.color[1].to_le_bytes());
        buf[16..20].copy_from_slice(&self.color[2].to_le_bytes());
        buf[20..24].copy_from_slice(&self.color[3].to_le_bytes());
        buf[24..28].copy_from_slice(&self.flags.to_le_bytes());
        buf[28..32].copy_from_slice(&self.frame_va.to_le_bytes());
        buf[32..36].copy_from_slice(&self.world_va.to_le_bytes());
        mem.write_bytes(self.handle, &buf)
    }
}

/// Registers `rw::world::RpLight*` shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<WorldState>>) {
    // RpLightCreate(light_type) -> light_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpLightCreate",
            Arc::new(move |cpu, mem, _dispatch| {
                let light_type = read_stack_arg(cpu, mem, 0)?;
                let light = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let handle = guard.alloc_handle(0x40);
                    let light = RpLight::new(handle, light_type);
                    guard.lights.insert(handle, light.clone());
                    light
                };
                light.write_guest_stub(mem)?;
                return_with_abi(cpu, mem, Abi::Cdecl, light.handle)?;
                Ok(())
            }),
        );
    }

    // RpLightDestroy(light_va) -> bool
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpLightDestroy",
            Arc::new(move |cpu, mem, _dispatch| {
                let light_va = read_stack_arg(cpu, mem, 0)?;
                let removed = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.lights.remove(&light_va).is_some()
                };
                return_with_abi(cpu, mem, Abi::Cdecl, u32::from(removed))?;
                Ok(())
            }),
        );
    }

    // RpLightSetColor(light_va, color_va) -> light_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpLightSetColor",
            Arc::new(move |cpu, mem, _dispatch| {
                let light_va = read_stack_arg(cpu, mem, 0)?;
                let color_va = read_stack_arg(cpu, mem, 1)?;
                if light_va != 0 && color_va != 0 {
                    let color = [
                        mem.read_f32(color_va)?,
                        mem.read_f32(color_va.wrapping_add(4))?,
                        mem.read_f32(color_va.wrapping_add(8))?,
                        mem.read_f32(color_va.wrapping_add(12))?,
                    ];
                    let updated = {
                        let mut guard = state.lock().expect("WorldState mutex poisoned");
                        guard.lights.get_mut(&light_va).map(|l| {
                            l.color = color;
                            l.clone()
                        })
                    };
                    if let Some(light) = updated {
                        light.write_guest_stub(mem)?;
                    }
                }
                return_with_abi(cpu, mem, Abi::Cdecl, light_va)?;
                Ok(())
            }),
        );
    }

    // RpLightSetRadius(light_va, radius_f32_bits) -> light_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpLightSetRadius",
            Arc::new(move |cpu, mem, _dispatch| {
                let light_va = read_stack_arg(cpu, mem, 0)?;
                let radius = f32::from_bits(read_stack_arg(cpu, mem, 1)?);
                let updated = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.lights.get_mut(&light_va).map(|l| {
                        l.radius = radius;
                        l.clone()
                    })
                };
                if let Some(light) = updated {
                    light.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, light_va)?;
                Ok(())
            }),
        );
    }

    // RpLightGetRadius(light_va) -> radius_f32_bits
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpLightGetRadius",
            Arc::new(move |cpu, mem, _dispatch| {
                let light_va = read_stack_arg(cpu, mem, 0)?;
                let radius_bits = {
                    let guard = state.lock().expect("WorldState mutex poisoned");
                    guard
                        .lights
                        .get(&light_va)
                        .map(|l| l.radius.to_bits())
                        .unwrap_or(0)
                };
                return_with_abi(cpu, mem, Abi::Cdecl, radius_bits)?;
                Ok(())
            }),
        );
    }

    // RpLightSetType(light_va, light_type) -> light_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpLightSetType",
            Arc::new(move |cpu, mem, _dispatch| {
                let light_va = read_stack_arg(cpu, mem, 0)?;
                let light_type = read_stack_arg(cpu, mem, 1)?;
                let updated = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.lights.get_mut(&light_va).map(|l| {
                        l.light_type = light_type;
                        l.clone()
                    })
                };
                if let Some(light) = updated {
                    light.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, light_va)?;
                Ok(())
            }),
        );
    }

    // RpLightGetType(light_va) -> light_type
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpLightGetType",
            Arc::new(move |cpu, mem, _dispatch| {
                let light_va = read_stack_arg(cpu, mem, 0)?;
                let light_type = {
                    let guard = state.lock().expect("WorldState mutex poisoned");
                    guard.lights.get(&light_va).map(|l| l.light_type).unwrap_or(0)
                };
                return_with_abi(cpu, mem, Abi::Cdecl, light_type)?;
                Ok(())
            }),
        );
    }

    // RpLightSetFrame(light_va, frame_va) -> light_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpLightSetFrame",
            Arc::new(move |cpu, mem, _dispatch| {
                let light_va = read_stack_arg(cpu, mem, 0)?;
                let frame_va = read_stack_arg(cpu, mem, 1)?;
                let updated = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.lights.get_mut(&light_va).map(|l| {
                        l.frame_va = frame_va;
                        l.clone()
                    })
                };
                if let Some(light) = updated {
                    light.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, light_va)?;
                Ok(())
            }),
        );
    }
}
