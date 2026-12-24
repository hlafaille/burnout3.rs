//! Xbox D3D8 draw-call shims (stub for Wave 5).

use std::sync::Arc;

use b3_runtime::DispatchTable;

use crate::D3d8Context;

/// Placeholder registration hook for Wave 5 draw-call implementation.
pub fn register(_table: &mut DispatchTable, _ctx: Arc<D3d8Context>) {}
