//! Portable RenderWare 3.6 `RwFrame` hierarchy with lazy LTM propagation (`baframe`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_runtime::{
    Abi, CpuContext, DispatchTable, ExecTrap, GuestMemory, MemFault, read_stack_arg,
    return_with_abi,
};
use glam::{Mat4, Vec3};

/// Guest `RwFrame` byte offset for the modelling `RwMatrix` (64 bytes).
pub const RW_FRAME_MODELLING_OFFSET: u32 = 0x10;
/// Guest `RwFrame` byte offset for the LTM `RwMatrix` (64 bytes).
pub const RW_FRAME_LTM_OFFSET: u32 = 0x50;
/// Guest `RwMatrix` byte offset for `flags` (preserved across matrix mirrors).
pub const RW_MATRIX_FLAGS_OFFSET: u32 = 0x0C;

/// Base synthetic guest VA for host-allocated `RwFrame` structs.
pub const FRAME_ALLOC_BASE: u32 = 0x0500_0000;
const FRAME_ALLOC_STRIDE: u32 = 0xB0;

/// RenderWare `RwOpCombineType` constants.
pub const RW_COMBINE_REPLACE: u32 = 0;
pub const RW_COMBINE_PRECONCAT: u32 = 1;
pub const RW_COMBINE_POSTCONCAT: u32 = 2;

/// Combines `current` and `op` according to RenderWare's `RwOpCombineType`.
pub fn combine_matrix(current: Mat4, op: Mat4, combine_type: u32) -> Mat4 {
    match combine_type {
        RW_COMBINE_REPLACE => op,
        RW_COMBINE_PRECONCAT => current * op,
        RW_COMBINE_POSTCONCAT => op * current,
        _ => op * current,
    }
}

/// Reads a 64-byte RenderWare `RwMatrix` from guest RAM at `va` as a column-major [`Mat4`].
pub fn read_rw_matrix(mem: &GuestMemory, va: u32) -> Result<Mat4, MemFault> {
    let rx = mem.read_f32(va)?;
    let ry = mem.read_f32(va.wrapping_add(0x04))?;
    let rz = mem.read_f32(va.wrapping_add(0x08))?;

    let ux = mem.read_f32(va.wrapping_add(0x10))?;
    let uy = mem.read_f32(va.wrapping_add(0x14))?;
    let uz = mem.read_f32(va.wrapping_add(0x18))?;

    let ax = mem.read_f32(va.wrapping_add(0x20))?;
    let ay = mem.read_f32(va.wrapping_add(0x24))?;
    let az = mem.read_f32(va.wrapping_add(0x28))?;

    let px = mem.read_f32(va.wrapping_add(0x30))?;
    let py = mem.read_f32(va.wrapping_add(0x34))?;
    let pz = mem.read_f32(va.wrapping_add(0x38))?;

    Ok(Mat4::from_cols_array(&[
        rx, ry, rz, 0.0, ux, uy, uz, 0.0, ax, ay, az, 0.0, px, py, pz, 1.0,
    ]))
}

/// Writes a [`Mat4`] into a 64-byte guest `RwMatrix` at `va`, preserving the
/// existing `flags` word at `va + 0x0C` (and padding fields at `+0x1C/+0x2C/+0x3C`).
pub fn write_rw_matrix_preserving_flags(
    mem: &GuestMemory,
    va: u32,
    mat: Mat4,
) -> Result<(), MemFault> {
    let saved_flags = mem.read_u32(va.wrapping_add(RW_MATRIX_FLAGS_OFFSET))?;
    let cols = mat.to_cols_array();

    mem.write_f32(va, cols[0])?;
    mem.write_f32(va.wrapping_add(0x04), cols[1])?;
    mem.write_f32(va.wrapping_add(0x08), cols[2])?;
    mem.write_u32(va.wrapping_add(RW_MATRIX_FLAGS_OFFSET), saved_flags)?;

    mem.write_f32(va.wrapping_add(0x10), cols[4])?;
    mem.write_f32(va.wrapping_add(0x14), cols[5])?;
    mem.write_f32(va.wrapping_add(0x18), cols[6])?;

    mem.write_f32(va.wrapping_add(0x20), cols[8])?;
    mem.write_f32(va.wrapping_add(0x24), cols[9])?;
    mem.write_f32(va.wrapping_add(0x28), cols[10])?;

    mem.write_f32(va.wrapping_add(0x30), cols[12])?;
    mem.write_f32(va.wrapping_add(0x34), cols[13])?;
    mem.write_f32(va.wrapping_add(0x38), cols[14])?;

    Ok(())
}

/// Reads a `RwV3d` (`f32 x, y, z`) from guest RAM at `va`.
fn read_v3d(mem: &GuestMemory, va: u32) -> Result<Vec3, MemFault> {
    Ok(Vec3::new(
        mem.read_f32(va)?,
        mem.read_f32(va.wrapping_add(0x04))?,
        mem.read_f32(va.wrapping_add(0x08))?,
    ))
}

/// Host-side node representing a single RenderWare `RwFrame`.
#[derive(Clone, Debug)]
pub struct RwFrameNode {
    pub va: u32,
    pub parent: Option<u32>,
    pub children: Vec<u32>,
    pub modelling: Mat4,
    pub ltm: Mat4,
    pub ltm_dirty: bool,
}

impl RwFrameNode {
    /// Creates a new identity-initialized frame node at `va`.
    pub fn new(va: u32) -> Self {
        Self {
            va,
            parent: None,
            children: Vec::new(),
            modelling: Mat4::IDENTITY,
            ltm: Mat4::IDENTITY,
            ltm_dirty: false,
        }
    }
}

/// Host-side hierarchy manager for RenderWare `RwFrame` objects with lazy LTM propagation.
#[derive(Clone, Debug)]
pub struct RwFrameState {
    nodes: HashMap<u32, RwFrameNode>,
    alloc_cursor: u32,
}

impl Default for RwFrameState {
    fn default() -> Self {
        Self::new()
    }
}

impl RwFrameState {
    /// Creates an empty [`RwFrameState`].
    pub fn new() -> Self {
        Self {
            nodes: HashMap::new(),
            alloc_cursor: FRAME_ALLOC_BASE,
        }
    }

    fn alloc_va(&mut self) -> u32 {
        let va = self.alloc_cursor;
        self.alloc_cursor = self.alloc_cursor.wrapping_add(FRAME_ALLOC_STRIDE);
        va
    }

    /// Creates a new `RwFrameNode`. If `va == 0`, allocates a synthetic guest VA.
    pub fn create(&mut self, va: u32) -> u32 {
        let handle = if va == 0 { self.alloc_va() } else { va };
        self.nodes.insert(handle, RwFrameNode::new(handle));
        handle
    }

    /// Destroys a `RwFrameNode`, detaching it from its parent and orphaning its children.
    pub fn destroy(&mut self, va: u32) -> bool {
        let Some(node) = self.nodes.remove(&va) else {
            return false;
        };
        if let Some(parent_va) = node.parent
            && let Some(parent) = self.nodes.get_mut(&parent_va)
        {
            parent.children.retain(|&c| c != va);
        }
        for child_va in node.children {
            if let Some(child) = self.nodes.get_mut(&child_va) {
                child.parent = None;
            }
            self.mark_dirty_recursive(child_va);
        }
        true
    }

    /// Returns `true` if `ancestor_va` is equal to or an ancestor of `va`.
    fn is_ancestor_or_self(&self, ancestor_va: u32, mut va: u32) -> bool {
        loop {
            if va == ancestor_va {
                return true;
            }
            match self.nodes.get(&va).and_then(|n| n.parent) {
                Some(p) => va = p,
                None => return false,
            }
        }
    }

    /// Attaches `child` under `parent`, detaching `child` from any previous parent.
    /// Marks `child` and all of its descendants dirty without recomputing LTMs.
    pub fn add_child(&mut self, parent: u32, child: u32) -> bool {
        if parent == child
            || !self.nodes.contains_key(&parent)
            || !self.nodes.contains_key(&child)
            || self.is_ancestor_or_self(child, parent)
        {
            return false;
        }

        if let Some(old_parent) = self.nodes.get(&child).and_then(|n| n.parent)
            && let Some(old) = self.nodes.get_mut(&old_parent)
        {
            old.children.retain(|&c| c != child);
        }

        if let Some(child_node) = self.nodes.get_mut(&child) {
            child_node.parent = Some(parent);
        }
        if let Some(parent_node) = self.nodes.get_mut(&parent)
            && !parent_node.children.contains(&child)
        {
            parent_node.children.push(child);
        }

        self.mark_dirty_recursive(child);
        true
    }

    /// Detaches `child` from its current parent and marks its subtree dirty.
    pub fn remove_child(&mut self, child: u32) -> bool {
        let Some(parent_va) = self.nodes.get(&child).and_then(|n| n.parent) else {
            return false;
        };
        if let Some(parent) = self.nodes.get_mut(&parent_va) {
            parent.children.retain(|&c| c != child);
        }
        if let Some(child_node) = self.nodes.get_mut(&child) {
            child_node.parent = None;
        }
        self.mark_dirty_recursive(child);
        true
    }

    /// Marks `va` and every descendant as having a stale LTM (lazy propagation).
    pub fn mark_dirty_recursive(&mut self, va: u32) {
        let mut stack = vec![va];
        while let Some(cur) = stack.pop() {
            if let Some(node) = self.nodes.get_mut(&cur) {
                node.ltm_dirty = true;
                for &child in &node.children {
                    stack.push(child);
                }
            }
        }
    }

    /// Translates a frame's modelling matrix and marks its subtree dirty.
    pub fn translate(&mut self, va: u32, offset: Vec3, combine_type: u32) -> bool {
        let Some(node) = self.nodes.get_mut(&va) else {
            return false;
        };
        let op = Mat4::from_translation(offset);
        node.modelling = combine_matrix(node.modelling, op, combine_type);
        self.mark_dirty_recursive(va);
        true
    }

    /// Rotates a frame's modelling matrix around `axis` by `angle_deg` degrees and marks its subtree dirty.
    pub fn rotate(&mut self, va: u32, axis: Vec3, angle_deg: f32, combine_type: u32) -> bool {
        let Some(node) = self.nodes.get_mut(&va) else {
            return false;
        };
        let normalized = axis.normalize_or_zero();
        if normalized == Vec3::ZERO {
            return false;
        }
        let op = Mat4::from_axis_angle(normalized, angle_deg.to_radians());
        node.modelling = combine_matrix(node.modelling, op, combine_type);
        self.mark_dirty_recursive(va);
        true
    }

    /// Applies an arbitrary matrix transform to a frame's modelling matrix and marks its subtree dirty.
    pub fn transform(&mut self, va: u32, mat: Mat4, combine_type: u32) -> bool {
        let Some(node) = self.nodes.get_mut(&va) else {
            return false;
        };
        node.modelling = combine_matrix(node.modelling, mat, combine_type);
        self.mark_dirty_recursive(va);
        true
    }

    /// Lazily recomputes LTMs along the ancestor chain from root down to `va`,
    /// only updating nodes marked dirty, and returns `va`'s up-to-date LTM.
    fn sync_ancestor_chain(&mut self, va: u32) -> Option<Mat4> {
        if !self.nodes.contains_key(&va) {
            return None;
        }
        let mut chain = Vec::new();
        let mut cur = va;
        loop {
            chain.push(cur);
            match self.nodes.get(&cur).and_then(|n| n.parent) {
                Some(p) if self.nodes.contains_key(&p) => cur = p,
                _ => break,
            }
        }
        chain.reverse();

        let mut parent_ltm = Mat4::IDENTITY;
        for id in chain {
            let node = self.nodes.get_mut(&id)?;
            if node.ltm_dirty {
                node.ltm = parent_ltm * node.modelling;
                node.ltm_dirty = false;
            }
            parent_ltm = node.ltm;
        }
        Some(parent_ltm)
    }

    /// Recomputes LTMs lazily for `va`'s ancestor chain and returns `va`'s LTM.
    pub fn get_ltm(&mut self, va: u32) -> Option<Mat4> {
        self.sync_ancestor_chain(va)
    }

    /// Returns `va`'s cached LTM without triggering lazy recomputation.
    pub fn get_ltm_cached(&self, va: u32) -> Option<Mat4> {
        self.nodes.get(&va).map(|n| n.ltm)
    }

    /// Returns whether `va`'s LTM is currently marked dirty.
    pub fn is_dirty(&self, va: u32) -> Option<bool> {
        self.nodes.get(&va).map(|n| n.ltm_dirty)
    }

    /// Updates `va`'s ancestor chain and propagates LTM updates to all dirty descendants.
    pub fn update_objects(&mut self, va: u32) -> Option<Mat4> {
        let root_ltm = self.sync_ancestor_chain(va)?;
        let mut stack = vec![(va, root_ltm)];
        while let Some((cur, cur_ltm)) = stack.pop() {
            let children = match self.nodes.get(&cur) {
                Some(n) => n.children.clone(),
                None => continue,
            };
            for child_va in children {
                if let Some(child) = self.nodes.get_mut(&child_va) {
                    if child.ltm_dirty {
                        child.ltm = cur_ltm * child.modelling;
                        child.ltm_dirty = false;
                    }
                    let child_ltm = child.ltm;
                    stack.push((child_va, child_ltm));
                }
            }
        }
        Some(root_ltm)
    }

    /// Mirrors `va`'s modelling (`+0x10`) and LTM (`+0x50`) matrices into guest RAM,
    /// preserving the existing `flags` word at matrix `+0x0C` for both.
    pub fn mirror_to_guest(&self, mem: &GuestMemory, va: u32) -> Result<(), MemFault> {
        if let Some(node) = self.nodes.get(&va) {
            write_rw_matrix_preserving_flags(
                mem,
                va.wrapping_add(RW_FRAME_MODELLING_OFFSET),
                node.modelling,
            )?;
            write_rw_matrix_preserving_flags(
                mem,
                va.wrapping_add(RW_FRAME_LTM_OFFSET),
                node.ltm,
            )?;
        }
        Ok(())
    }

    /// Returns a snapshot of `va`'s direct children.
    pub fn children_of(&self, va: u32) -> Vec<u32> {
        self.nodes
            .get(&va)
            .map(|n| n.children.clone())
            .unwrap_or_default()
    }

    /// Returns an immutable reference to a frame node.
    pub fn get_node(&self, va: u32) -> Option<&RwFrameNode> {
        self.nodes.get(&va)
    }

    /// Invokes guest callback `callback_va(child_va, data_va)` for each direct child of `va`.
    /// Stops early if the callback returns `0`.
    pub fn for_all_children(
        &self,
        va: u32,
        ctx: &mut CpuContext,
        mem: &GuestMemory,
        dispatch: &DispatchTable,
        callback_va: u32,
        data_va: u32,
    ) -> Result<u32, ExecTrap> {
        if callback_va == 0 {
            return Ok(va);
        }
        for child_va in self.children_of(va) {
            let cont = dispatch.call_guest(ctx, mem, Abi::Cdecl, callback_va, &[child_va, data_va])?;
            if cont == 0 {
                break;
            }
        }
        Ok(va)
    }
}

/// Registers portable RenderWare `RwFrame` shims into `table`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<RwFrameState>>) {
    // RwFrameCreate() -> RwFrame*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwFrameCreate",
        Arc::new(move |ctx, mem, _table| {
            let va = s.lock().expect("RwFrameState mutex poisoned").create(0);
            s.lock()
                .expect("RwFrameState mutex poisoned")
                .mirror_to_guest(mem, va)?;
            return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            Ok(())
        }),
    );

    // RwFrameDestroy(frame) -> RwBool
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwFrameDestroy",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let ok = s.lock().expect("RwFrameState mutex poisoned").destroy(va);
            return_with_abi(ctx, mem, Abi::Cdecl, u32::from(ok))?;
            Ok(())
        }),
    );

    // RwFrameAddChild(parent, child) -> parent
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwFrameAddChild",
        Arc::new(move |ctx, mem, _table| {
            let parent = read_stack_arg(ctx, mem, 0)?;
            let child = read_stack_arg(ctx, mem, 1)?;
            let ok = s.lock().expect("RwFrameState mutex poisoned").add_child(parent, child);
            return_with_abi(ctx, mem, Abi::Cdecl, if ok { parent } else { 0 })?;
            Ok(())
        }),
    );

    // RwFrameRemoveChild(child) -> child
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwFrameRemoveChild",
        Arc::new(move |ctx, mem, _table| {
            let child = read_stack_arg(ctx, mem, 0)?;
            let ok = s.lock().expect("RwFrameState mutex poisoned").remove_child(child);
            return_with_abi(ctx, mem, Abi::Cdecl, if ok { child } else { 0 })?;
            Ok(())
        }),
    );

    // RwFrameTranslate(frame, translation*, combineOp) -> frame
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwFrameTranslate",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let vec_va = read_stack_arg(ctx, mem, 1)?;
            let combine = read_stack_arg(ctx, mem, 2)?;
            if va == 0 || vec_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }
            let offset = read_v3d(mem, vec_va)?;
            let mut guard = s.lock().expect("RwFrameState mutex poisoned");
            let ok = guard.translate(va, offset, combine);
            if ok {
                guard.mirror_to_guest(mem, va)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, if ok { va } else { 0 })?;
            Ok(())
        }),
    );

    // RwFrameRotate(frame, axis*, angle_deg_bits, combineOp) -> frame
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwFrameRotate",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let axis_va = read_stack_arg(ctx, mem, 1)?;
            let angle_deg = f32::from_bits(read_stack_arg(ctx, mem, 2)?);
            let combine = read_stack_arg(ctx, mem, 3)?;
            if va == 0 || axis_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }
            let axis = read_v3d(mem, axis_va)?;
            let mut guard = s.lock().expect("RwFrameState mutex poisoned");
            let ok = guard.rotate(va, axis, angle_deg, combine);
            if ok {
                guard.mirror_to_guest(mem, va)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, if ok { va } else { 0 })?;
            Ok(())
        }),
    );

    // RwFrameTransform(frame, matrix*, combineOp) -> frame
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwFrameTransform",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let mat_va = read_stack_arg(ctx, mem, 1)?;
            let combine = read_stack_arg(ctx, mem, 2)?;
            if va == 0 || mat_va == 0 {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
                return Ok(());
            }
            let mat = read_rw_matrix(mem, mat_va)?;
            let mut guard = s.lock().expect("RwFrameState mutex poisoned");
            let ok = guard.transform(va, mat, combine);
            if ok {
                guard.mirror_to_guest(mem, va)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, if ok { va } else { 0 })?;
            Ok(())
        }),
    );

    // RwFrameUpdateObjects(frame) -> frame
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwFrameUpdateObjects",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let mut guard = s.lock().expect("RwFrameState mutex poisoned");
            if guard.update_objects(va).is_some() {
                // Mirror updated frame and descendants into guest RAM.
                let mut stack = vec![va];
                while let Some(cur) = stack.pop() {
                    guard.mirror_to_guest(mem, cur)?;
                    for child in guard.children_of(cur) {
                        stack.push(child);
                    }
                }
                return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            } else {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
            }
            Ok(())
        }),
    );

    // RwFrameGetLTM(frame) -> RwMatrix*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwFrameGetLTM",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let mut guard = s.lock().expect("RwFrameState mutex poisoned");
            if guard.get_ltm(va).is_some() {
                guard.mirror_to_guest(mem, va)?;
                return_with_abi(ctx, mem, Abi::Cdecl, va.wrapping_add(RW_FRAME_LTM_OFFSET))?;
            } else {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
            }
            Ok(())
        }),
    );

    // RwFrameGetMatrix(frame) -> RwMatrix*
    let s = Arc::clone(&state);
    table.register_native_symbol(
        "rw::core::RwFrameGetMatrix",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let exists = s.lock().expect("RwFrameState mutex poisoned").get_node(va).is_some();
            let ret = if exists {
                va.wrapping_add(RW_FRAME_MODELLING_OFFSET)
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Cdecl, ret)?;
            Ok(())
        }),
    );

    // RwFrameForAllChildren(frame, callBack, data) -> frame
    table.register_native_symbol(
        "rw::core::RwFrameForAllChildren",
        Arc::new(move |ctx, mem, dispatch| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let cb_va = read_stack_arg(ctx, mem, 1)?;
            let data_va = read_stack_arg(ctx, mem, 2)?;
            // Clone children list before releasing mutex so guest callbacks may re-enter.
            let children = state.lock().expect("RwFrameState mutex poisoned").children_of(va);
            if cb_va != 0 {
                for child_va in children {
                    let cont = dispatch.call_guest(ctx, mem, Abi::Cdecl, cb_va, &[child_va, data_va])?;
                    if cont == 0 {
                        break;
                    }
                }
            }
            return_with_abi(ctx, mem, Abi::Cdecl, va)?;
            Ok(())
        }),
    );
}
