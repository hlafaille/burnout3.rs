//! Portable RenderWare 3.6 engine lifecycle state and shims (`badevice`).

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

/// RenderWare 3.6 engine version constant (`3.6.0.3`).
pub const RW_ENGINE_VERSION: u32 = 0x36003;

/// Default simulated framebuffer width in pixels.
pub const DEFAULT_WIDTH: u32 = 640;

/// Default simulated framebuffer height in pixels.
pub const DEFAULT_HEIGHT: u32 = 480;

/// Lifecycle phase of the RenderWare engine instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RwEnginePhase {
    #[default]
    Uninitialized,
    Initialized,
    Opened,
    Started,
}

/// Host-side state tracking the RenderWare 3.6 engine lifecycle.
#[derive(Clone, Debug)]
pub struct RwEngineState {
    pub phase: RwEnginePhase,
    pub memory_funcs_va: u32,
    pub arena_size: u32,
    pub open_params_va: u32,
    pub current_subsystem: u32,
    pub num_subsystems: u32,
    pub current_video_mode: u32,
    pub num_video_modes: u32,
    pub screen_width: u32,
    pub screen_height: u32,
}

impl Default for RwEngineState {
    fn default() -> Self {
        Self::new()
    }
}

impl RwEngineState {
    /// Creates a new uninitialized [`RwEngineState`].
    pub fn new() -> Self {
        Self {
            phase: RwEnginePhase::Uninitialized,
            memory_funcs_va: 0,
            arena_size: 0,
            open_params_va: 0,
            current_subsystem: 0,
            num_subsystems: 1,
            current_video_mode: 0,
            num_video_modes: 1,
            screen_width: DEFAULT_WIDTH,
            screen_height: DEFAULT_HEIGHT,
        }
    }

    /// Transitions from `Uninitialized` to `Initialized`.
    pub fn init(&mut self, memory_funcs_va: u32, arena_size: u32) -> bool {
        if self.phase != RwEnginePhase::Uninitialized {
            return false;
        }
        self.memory_funcs_va = memory_funcs_va;
        self.arena_size = arena_size;
        self.phase = RwEnginePhase::Initialized;
        true
    }

    /// Transitions from `Initialized` to `Opened`.
    pub fn open(&mut self, open_params_va: u32) -> bool {
        if self.phase != RwEnginePhase::Initialized {
            return false;
        }
        self.open_params_va = open_params_va;
        self.phase = RwEnginePhase::Opened;
        true
    }

    /// Transitions from `Opened` to `Started`.
    pub fn start(&mut self) -> bool {
        if self.phase != RwEnginePhase::Opened {
            return false;
        }
        self.phase = RwEnginePhase::Started;
        true
    }

    /// Transitions from `Started` back to `Opened`.
    pub fn stop(&mut self) -> bool {
        if self.phase != RwEnginePhase::Started {
            return false;
        }
        self.phase = RwEnginePhase::Opened;
        true
    }

    /// Transitions from `Opened` back to `Initialized`.
    pub fn close(&mut self) -> bool {
        if self.phase != RwEnginePhase::Opened {
            return false;
        }
        self.open_params_va = 0;
        self.phase = RwEnginePhase::Initialized;
        true
    }

    /// Transitions from `Initialized` back to `Uninitialized`.
    pub fn term(&mut self) -> bool {
        if self.phase != RwEnginePhase::Initialized {
            return false;
        }
        self.memory_funcs_va = 0;
        self.arena_size = 0;
        self.phase = RwEnginePhase::Uninitialized;
        true
    }

    /// Returns `true` when the engine is in the `Started` phase.
    pub fn is_started(&self) -> bool {
        self.phase == RwEnginePhase::Started
    }
}

/// Registers portable RenderWare engine lifecycle shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<RwEngineState>>) {
    // RwEngineInit(memFuncs, initFlags, resArenaSize) -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineInit",
        Arc::new(move |ctx, mem, _table| {
            let mem_funcs_va = read_stack_arg(ctx, mem, 0)?;
            let _init_flags = read_stack_arg(ctx, mem, 1)?;
            let arena_size = read_stack_arg(ctx, mem, 2)?;
            let ok = s.lock().expect("RwEngineState mutex poisoned").init(mem_funcs_va, arena_size);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwEngineOpen(initParams) -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineOpen",
        Arc::new(move |ctx, mem, _table| {
            let open_params_va = read_stack_arg(ctx, mem, 0)?;
            let ok = s.lock().expect("RwEngineState mutex poisoned").open(open_params_va);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwEngineStart() -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineStart",
        Arc::new(move |ctx, mem, _table| {
            let ok = s.lock().expect("RwEngineState mutex poisoned").start();
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwEngineStop() -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineStop",
        Arc::new(move |ctx, mem, _table| {
            let ok = s.lock().expect("RwEngineState mutex poisoned").stop();
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwEngineClose() -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineClose",
        Arc::new(move |ctx, mem, _table| {
            let ok = s.lock().expect("RwEngineState mutex poisoned").close();
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwEngineTerm() -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineTerm",
        Arc::new(move |ctx, mem, _table| {
            let ok = s.lock().expect("RwEngineState mutex poisoned").term();
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwEngineGetVersion() -> RwUInt32
    table.register_native_symbol(
        "rw::core::RwEngineGetVersion",
        Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Cdecl, RW_ENGINE_VERSION)?;
            Ok(())
        }),
    );

    // RwEngineGetNumSubSystems() -> RwInt32
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineGetNumSubSystems",
        Arc::new(move |ctx, mem, _table| {
            let n = s.lock().expect("RwEngineState mutex poisoned").num_subsystems;
            return_with_abi(ctx, mem, Abi::Cdecl, n)?;
            Ok(())
        }),
    );

    // RwEngineGetCurrentSubSystem() -> RwInt32
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineGetCurrentSubSystem",
        Arc::new(move |ctx, mem, _table| {
            let cur = s.lock().expect("RwEngineState mutex poisoned").current_subsystem;
            return_with_abi(ctx, mem, Abi::Cdecl, cur)?;
            Ok(())
        }),
    );

    // RwEngineSetSubSystem(subSystemIndex) -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineSetSubSystem",
        Arc::new(move |ctx, mem, _table| {
            let idx = read_stack_arg(ctx, mem, 0)?;
            let mut guard = s.lock().expect("RwEngineState mutex poisoned");
            let ok = idx < guard.num_subsystems;
            if ok {
                guard.current_subsystem = idx;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwEngineGetNumVideoModes() -> RwInt32
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineGetNumVideoModes",
        Arc::new(move |ctx, mem, _table| {
            let n = s.lock().expect("RwEngineState mutex poisoned").num_video_modes;
            return_with_abi(ctx, mem, Abi::Cdecl, n)?;
            Ok(())
        }),
    );

    // RwEngineGetCurrentVideoMode() -> RwInt32
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwEngineGetCurrentVideoMode",
        Arc::new(move |ctx, mem, _table| {
            let cur = s.lock().expect("RwEngineState mutex poisoned").current_video_mode;
            return_with_abi(ctx, mem, Abi::Cdecl, cur)?;
            Ok(())
        }),
    );

    // RwEngineSetVideoMode(modeIndex) -> RwBool
    table.register_native_symbol(
        "rw::core::RwEngineSetVideoMode",
        Arc::new(move |ctx, mem, _table| {
            let idx = read_stack_arg(ctx, mem, 0)?;
            let mut guard = state.lock().expect("RwEngineState mutex poisoned");
            let ok = idx < guard.num_video_modes;
            if ok {
                guard.current_video_mode = idx;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );
}
