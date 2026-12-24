//! Xbox kernel thread and synchronization ordinal shims (implemented in Wave 5).

use std::sync::Arc;

use b3_runtime::DispatchTable;

use crate::state::XboxKernelState;

pub fn register(_table: &mut DispatchTable, _kernel: Arc<XboxKernelState>) {}
