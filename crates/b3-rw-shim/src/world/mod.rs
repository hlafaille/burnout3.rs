//! RenderWare 3.6 portable `world` plugin shims (`b3_rw_shim::world`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_runtime::DispatchTable;

pub mod baclump;
pub mod bageomet;
pub mod balight;
pub mod bamateri;
pub mod baworld;

pub use baclump::{
    RW_FRAME_RECORD_SIZE, RW_ID_ATOMIC, RW_ID_CLUMP, RW_ID_FRAMELIST, RpAtomic, RpClump,
    RwFrameRecord, parse_clump_bytes,
};
pub use bageomet::{
    RP_GEOMETRY_LIGHT, RP_GEOMETRY_MODULATEMATERIALCOLOR, RP_GEOMETRY_NATIVE, RP_GEOMETRY_NORMALS,
    RP_GEOMETRY_POSITIONS, RP_GEOMETRY_PRELIT, RP_GEOMETRY_TEXTURED, RP_GEOMETRY_TEXTURED2,
    RP_GEOMETRY_TRISTRIP, RW_ID_GEOMETRY, RW_ID_GEOMETRYLIST, RpGeometry, RpGeometryHeader,
};
pub use balight::{
    RP_LIGHT_TYPE_AMBIENT, RP_LIGHT_TYPE_DIRECTIONAL, RP_LIGHT_TYPE_POINT, RP_LIGHT_TYPE_SPOT,
    RP_LIGHT_TYPE_SPOT_SOFT, RpLight,
};
pub use bamateri::{
    RW_CHUNK_HEADER_SIZE, RW_ID_EXTENSION, RW_ID_MATERIAL, RW_ID_MATLIST, RW_ID_STRING,
    RW_ID_STRUCT, RW_ID_TEXTURE, RpMatList, RpMaterial, RwChunkHeader, RwRgba, RwSurfaceProperties,
};
pub use baworld::RpWorld;

/// Base guest VA reserved for synthetic RenderWare `world` object handles.
const WORLD_HANDLE_BASE: u32 = 0x6E00_0000;

/// Shared state tracking live RenderWare `world` objects and handles.
#[derive(Debug)]
pub struct WorldState {
    /// Whether `RpWorldPluginAttach` has been invoked.
    pub plugin_attached: bool,
    /// Active `RpMaterial` objects indexed by guest VA handle.
    pub materials: HashMap<u32, RpMaterial>,
    /// Active `RpLight` objects indexed by guest VA handle.
    pub lights: HashMap<u32, RpLight>,
    /// Active `RpGeometry` objects indexed by guest VA handle.
    pub geometries: HashMap<u32, RpGeometry>,
    /// Active `RpAtomic` objects indexed by guest VA handle.
    pub atomics: HashMap<u32, RpAtomic>,
    /// Active `RpClump` objects indexed by guest VA handle.
    pub clumps: HashMap<u32, RpClump>,
    /// Active `RpWorld` objects indexed by guest VA handle.
    pub worlds: HashMap<u32, RpWorld>,
    next_va: u32,
}

impl Default for WorldState {
    fn default() -> Self {
        Self::new()
    }
}

impl WorldState {
    /// Creates an empty [`WorldState`].
    pub fn new() -> Self {
        Self {
            plugin_attached: false,
            materials: HashMap::new(),
            lights: HashMap::new(),
            geometries: HashMap::new(),
            atomics: HashMap::new(),
            clumps: HashMap::new(),
            worlds: HashMap::new(),
            next_va: WORLD_HANDLE_BASE,
        }
    }

    /// Allocates a deterministic 16-byte-aligned synthetic handle VA.
    pub fn alloc_handle(&mut self, size: u32) -> u32 {
        let aligned = (size.max(16) + 15) & !15;
        let va = self.next_va;
        self.next_va = self.next_va.wrapping_add(aligned);
        va
    }
}

/// Registers all `rw::world::*` shims into `table` with a fresh [`WorldState`].
pub fn register_all(table: &mut DispatchTable) {
    let state = Arc::new(Mutex::new(WorldState::new()));
    register_all_with_state(table, state);
}

/// Registers all `rw::world::*` shims into `table` sharing `state`.
pub fn register_all_with_state(table: &mut DispatchTable, state: Arc<Mutex<WorldState>>) {
    bamateri::register(table, Arc::clone(&state));
    balight::register(table, Arc::clone(&state));
    bageomet::register(table, Arc::clone(&state));
    baclump::register(table, Arc::clone(&state));
    baworld::register(table, Arc::clone(&state));
}
