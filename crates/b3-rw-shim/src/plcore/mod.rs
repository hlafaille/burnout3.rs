//! RenderWare 3.6 portable core layer (`b3_rw_shim::plcore`).

use b3_runtime::DispatchTable;

pub mod babinary;
pub mod bacolor;
pub mod baerr;
pub mod bafsys;
pub mod bamatrix;
pub mod bamemory;
pub mod bastream;
pub mod batkbin;
pub mod batkreg;
pub mod bavector;
pub mod rwstring;

pub use bacolor::{RwRGBA, RwRGBAReal};
pub use baerr::RwError;
pub use bamatrix::{
    RW_COMBINE_POSTCONCAT, RW_COMBINE_PRECONCAT, RW_COMBINE_REPLACE, RW_MATRIX_TYPE_IDENTITY,
    RW_MATRIX_TYPE_MASK, RW_MATRIX_TYPE_NORMAL, RW_MATRIX_TYPE_ORTHOGONAL, RwMatrix,
    rw_matrix_invert, rw_matrix_multiply, rw_matrix_rotate, rw_matrix_scale, rw_matrix_translate,
};
pub use bamemory::{RwFreeList, RwFreeListManager};
pub use bavector::{
    RwV2d, RwV3d, RwV3dLength, RwV3dNormalize, RwV3dTransformPoints, RwV3dTransformVectors,
};
pub use rwstring::{rwstrcmp, rwstrcpy, rwstricmp, rwstrlen};

/// Registers all Wave 7 P07-T2 (`plcore` Part A) symbolic shims into `table`.
pub fn register_part_a(table: &mut DispatchTable) {
    bavector::register(table);
    bamatrix::register(table);
    bacolor::register(table);
    bamemory::register(table);
    baerr::register(table);
    rwstring::register(table);
}

/// Registers all Wave 7 P07-T3 (`plcore` Part B) symbolic shims into `table`.
pub fn register_part_b(table: &mut DispatchTable) {
    let streams = std::sync::Arc::new(std::sync::Mutex::new(bastream::RwStreamState::new()));
    let fsys = std::sync::Arc::new(std::sync::Mutex::new(bafsys::RwFileSystemState::new()));
    let registry = std::sync::Arc::new(std::sync::Mutex::new(batkreg::RwPluginRegistry::new(0)));
    bastream::register(table, std::sync::Arc::clone(&streams));
    babinary::register(table, std::sync::Arc::clone(&streams));
    bafsys::register(table, fsys);
    batkreg::register(table, std::sync::Arc::clone(&registry));
    batkbin::register(table, registry, streams);
}

/// Registers all promoted `plcore` symbolic shims (Parts A + B).
pub fn register_all(table: &mut DispatchTable) {
    register_part_a(table);
    register_part_b(table);
}
