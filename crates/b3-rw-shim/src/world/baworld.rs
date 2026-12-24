//! RenderWare 3.6 `RpWorld` plugin attachment, scene membership, and render traversal.

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi};

use super::WorldState;

/// Clean-room representation of a RenderWare `RpWorld`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RpWorld {
    /// Guest virtual address handle identifying this world.
    pub handle: u32,
    /// Clumps attached to this world.
    pub clump_vas: Vec<u32>,
    /// Standalone atomics attached to this world.
    pub atomic_vas: Vec<u32>,
    /// Lights attached to this world.
    pub light_vas: Vec<u32>,
    /// Cameras attached to this world.
    pub camera_vas: Vec<u32>,
    /// Number of times `RpWorldRender` has been invoked.
    pub render_count: u32,
}

impl RpWorld {
    /// Creates an empty world.
    pub fn new(handle: u32) -> Self {
        Self {
            handle,
            ..Self::default()
        }
    }

    /// Writes a compact guest-visible world stub.
    pub fn write_guest_stub(&self, mem: &GuestMemory) -> Result<(), MemFault> {
        let mut buf = [0u8; 20];
        buf[0..4].copy_from_slice(&(self.clump_vas.len() as u32).to_le_bytes());
        buf[4..8].copy_from_slice(&(self.atomic_vas.len() as u32).to_le_bytes());
        buf[8..12].copy_from_slice(&(self.light_vas.len() as u32).to_le_bytes());
        buf[12..16].copy_from_slice(&(self.camera_vas.len() as u32).to_le_bytes());
        buf[16..20].copy_from_slice(&self.render_count.to_le_bytes());
        mem.write_bytes(self.handle, &buf)
    }
}

/// Registers `rw::world::RpWorld*` shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<WorldState>>) {
    // RpWorldPluginAttach() -> bool (1)
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldPluginAttach",
            Arc::new(move |cpu, mem, _dispatch| {
                let mut guard = state.lock().expect("WorldState mutex poisoned");
                guard.plugin_attached = true;
                drop(guard);
                return_with_abi(cpu, mem, Abi::Cdecl, 1)?;
                Ok(())
            }),
        );
    }

    // RpWorldCreate(bbox_va) -> world_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldCreate",
            Arc::new(move |cpu, mem, _dispatch| {
                let world = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let handle = guard.alloc_handle(0x40);
                    let world = RpWorld::new(handle);
                    guard.worlds.insert(handle, world.clone());
                    world
                };
                world.write_guest_stub(mem)?;
                return_with_abi(cpu, mem, Abi::Cdecl, world.handle)?;
                Ok(())
            }),
        );
    }

    // RpWorldDestroy(world_va) -> bool
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldDestroy",
            Arc::new(move |cpu, mem, _dispatch| {
                let world_va = read_stack_arg(cpu, mem, 0)?;
                let removed = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.worlds.remove(&world_va).is_some()
                };
                return_with_abi(cpu, mem, Abi::Cdecl, u32::from(removed))?;
                Ok(())
            }),
        );
    }

    // RpWorldAddClump(world_va, clump_va) -> world_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldAddClump",
            Arc::new(move |cpu, mem, _dispatch| {
                let world_va = read_stack_arg(cpu, mem, 0)?;
                let clump_va = read_stack_arg(cpu, mem, 1)?;
                let (world_snap, clump_snap) = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let w = guard.worlds.get_mut(&world_va).map(|world| {
                        if !world.clump_vas.contains(&clump_va) {
                            world.clump_vas.push(clump_va);
                        }
                        world.clone()
                    });
                    let c = guard.clumps.get_mut(&clump_va).map(|clump| {
                        clump.world_va = world_va;
                        clump.clone()
                    });
                    (w, c)
                };
                if let Some(w) = world_snap {
                    w.write_guest_stub(mem)?;
                }
                if let Some(c) = clump_snap {
                    c.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, world_va)?;
                Ok(())
            }),
        );
    }

    // RpWorldRemoveClump(world_va, clump_va) -> world_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldRemoveClump",
            Arc::new(move |cpu, mem, _dispatch| {
                let world_va = read_stack_arg(cpu, mem, 0)?;
                let clump_va = read_stack_arg(cpu, mem, 1)?;
                let (world_snap, clump_snap) = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let w = guard.worlds.get_mut(&world_va).map(|world| {
                        world.clump_vas.retain(|&v| v != clump_va);
                        world.clone()
                    });
                    let c = guard.clumps.get_mut(&clump_va).map(|clump| {
                        if clump.world_va == world_va {
                            clump.world_va = 0;
                        }
                        clump.clone()
                    });
                    (w, c)
                };
                if let Some(w) = world_snap {
                    w.write_guest_stub(mem)?;
                }
                if let Some(c) = clump_snap {
                    c.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, world_va)?;
                Ok(())
            }),
        );
    }

    // RpWorldAddAtomic(world_va, atomic_va) -> world_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldAddAtomic",
            Arc::new(move |cpu, mem, _dispatch| {
                let world_va = read_stack_arg(cpu, mem, 0)?;
                let atomic_va = read_stack_arg(cpu, mem, 1)?;
                let (world_snap, atomic_snap) = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let w = guard.worlds.get_mut(&world_va).map(|world| {
                        if !world.atomic_vas.contains(&atomic_va) {
                            world.atomic_vas.push(atomic_va);
                        }
                        world.clone()
                    });
                    let a = guard.atomics.get_mut(&atomic_va).map(|atomic| {
                        atomic.world_va = world_va;
                        atomic.clone()
                    });
                    (w, a)
                };
                if let Some(w) = world_snap {
                    w.write_guest_stub(mem)?;
                }
                if let Some(a) = atomic_snap {
                    a.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, world_va)?;
                Ok(())
            }),
        );
    }

    // RpWorldRemoveAtomic(world_va, atomic_va) -> world_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldRemoveAtomic",
            Arc::new(move |cpu, mem, _dispatch| {
                let world_va = read_stack_arg(cpu, mem, 0)?;
                let atomic_va = read_stack_arg(cpu, mem, 1)?;
                let (world_snap, atomic_snap) = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let w = guard.worlds.get_mut(&world_va).map(|world| {
                        world.atomic_vas.retain(|&v| v != atomic_va);
                        world.clone()
                    });
                    let a = guard.atomics.get_mut(&atomic_va).map(|atomic| {
                        if atomic.world_va == world_va {
                            atomic.world_va = 0;
                        }
                        atomic.clone()
                    });
                    (w, a)
                };
                if let Some(w) = world_snap {
                    w.write_guest_stub(mem)?;
                }
                if let Some(a) = atomic_snap {
                    a.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, world_va)?;
                Ok(())
            }),
        );
    }

    // RpWorldAddLight(world_va, light_va) -> world_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldAddLight",
            Arc::new(move |cpu, mem, _dispatch| {
                let world_va = read_stack_arg(cpu, mem, 0)?;
                let light_va = read_stack_arg(cpu, mem, 1)?;
                let (world_snap, light_snap) = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let w = guard.worlds.get_mut(&world_va).map(|world| {
                        if !world.light_vas.contains(&light_va) {
                            world.light_vas.push(light_va);
                        }
                        world.clone()
                    });
                    let l = guard.lights.get_mut(&light_va).map(|light| {
                        light.world_va = world_va;
                        light.clone()
                    });
                    (w, l)
                };
                if let Some(w) = world_snap {
                    w.write_guest_stub(mem)?;
                }
                if let Some(l) = light_snap {
                    l.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, world_va)?;
                Ok(())
            }),
        );
    }

    // RpWorldRemoveLight(world_va, light_va) -> world_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldRemoveLight",
            Arc::new(move |cpu, mem, _dispatch| {
                let world_va = read_stack_arg(cpu, mem, 0)?;
                let light_va = read_stack_arg(cpu, mem, 1)?;
                let (world_snap, light_snap) = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let w = guard.worlds.get_mut(&world_va).map(|world| {
                        world.light_vas.retain(|&v| v != light_va);
                        world.clone()
                    });
                    let l = guard.lights.get_mut(&light_va).map(|light| {
                        if light.world_va == world_va {
                            light.world_va = 0;
                        }
                        light.clone()
                    });
                    (w, l)
                };
                if let Some(w) = world_snap {
                    w.write_guest_stub(mem)?;
                }
                if let Some(l) = light_snap {
                    l.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, world_va)?;
                Ok(())
            }),
        );
    }

    // RpWorldAddCamera(world_va, camera_va) -> world_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldAddCamera",
            Arc::new(move |cpu, mem, _dispatch| {
                let world_va = read_stack_arg(cpu, mem, 0)?;
                let camera_va = read_stack_arg(cpu, mem, 1)?;
                let world_snap = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.worlds.get_mut(&world_va).map(|world| {
                        if !world.camera_vas.contains(&camera_va) {
                            world.camera_vas.push(camera_va);
                        }
                        world.clone()
                    })
                };
                if let Some(w) = world_snap {
                    w.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, world_va)?;
                Ok(())
            }),
        );
    }

    // RpWorldRemoveCamera(world_va, camera_va) -> world_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldRemoveCamera",
            Arc::new(move |cpu, mem, _dispatch| {
                let world_va = read_stack_arg(cpu, mem, 0)?;
                let camera_va = read_stack_arg(cpu, mem, 1)?;
                let world_snap = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    guard.worlds.get_mut(&world_va).map(|world| {
                        world.camera_vas.retain(|&v| v != camera_va);
                        world.clone()
                    })
                };
                if let Some(w) = world_snap {
                    w.write_guest_stub(mem)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, world_va)?;
                Ok(())
            }),
        );
    }

    // RpWorldRender(world_va) -> world_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::world::RpWorldRender",
            Arc::new(move |cpu, mem, dispatch| {
                let world_va = read_stack_arg(cpu, mem, 0)?;
                let (world_snap, render_items) = {
                    let mut guard = state.lock().expect("WorldState mutex poisoned");
                    let mut items = Vec::new();
                    let w = if let Some(world) = guard.worlds.get_mut(&world_va) {
                        world.render_count = world.render_count.saturating_add(1);
                        let mut all_atomics = world.atomic_vas.clone();
                        let clump_vas = world.clump_vas.clone();
                        let world_clone = world.clone();
                        for clump_va in &clump_vas {
                            if let Some(clump) = guard.clumps.get(clump_va) {
                                all_atomics.extend_from_slice(&clump.atomic_vas);
                            }
                        }
                        for atomic_va in all_atomics {
                            if let Some(atomic) = guard.atomics.get(&atomic_va) {
                                items.push((
                                    atomic.handle,
                                    atomic.pipeline_va,
                                    atomic.render_callback_va,
                                ));
                            }
                        }
                        Some(world_clone)
                    } else {
                        None
                    };
                    (w, items)
                };
                if let Some(w) = world_snap {
                    w.write_guest_stub(mem)?;
                }
                for (atomic_va, pipeline_va, callback_va) in render_items {
                    if callback_va != 0 {
                        dispatch.call_guest(
                            cpu,
                            mem,
                            Abi::Cdecl,
                            callback_va,
                            &[pipeline_va, atomic_va],
                        )?;
                    }
                }
                return_with_abi(cpu, mem, Abi::Cdecl, world_va)?;
                Ok(())
            }),
        );
    }
}
