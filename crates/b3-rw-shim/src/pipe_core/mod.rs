//! RenderWare 3.6 PowerPipe core (`RxPipeline`, `RxPipelineNode`, `RxPipelineExecute`, `RwIm3D*`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_runtime::{
    Abi, CpuContext, DispatchTable, ExecTrap, GuestMemory, SENTINEL_RETURN_VA, push_args_for_abi,
    read_stack_arg, return_with_abi,
};

use crate::pipe_xbox::PipeXboxContext;

/// Base guest VA reserved for synthetic PowerPipe pipeline handles.
const PIPE_HANDLE_BASE: u32 = 0x6E40_0000;

/// Single executable node within an [`RxPipeline`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RxPipelineNode {
    /// Human-readable node label (useful for diagnostics and traces).
    pub name: String,
    /// Guest or synthetic thunk VA for this node's `node_body` handler.
    pub node_body_va: u32,
    /// Optional guest VA pointing to node private data.
    pub private_data_va: u32,
    /// Number of logical input clusters declared for this node.
    pub input_count: u32,
    /// Number of logical output clusters declared for this node.
    pub output_count: u32,
}

impl RxPipelineNode {
    /// Creates a new pipeline node targeting `node_body_va`.
    pub fn new(name: impl Into<String>, node_body_va: u32, private_data_va: u32) -> Self {
        Self {
            name: name.into(),
            node_body_va,
            private_data_va,
            input_count: 1,
            output_count: 1,
        }
    }
}

/// Ordered chain of [`RxPipelineNode`] stages executed by `RxPipelineExecute`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RxPipeline {
    /// Guest virtual address handle identifying this pipeline.
    pub handle: u32,
    /// Ordered node chain executed sequentially.
    pub nodes: Vec<RxPipelineNode>,
    /// Whether the pipeline has been locked after node wiring.
    pub locked: bool,
    /// Number of times `RxPipelineExecute` ran this pipeline.
    pub execution_count: u32,
}

impl RxPipeline {
    /// Creates an empty unlocked pipeline.
    pub fn new(handle: u32) -> Self {
        Self {
            handle,
            nodes: Vec::new(),
            locked: false,
            execution_count: 0,
        }
    }

    /// Appends a node to the execution chain.
    pub fn push_node(&mut self, node: RxPipelineNode) {
        self.nodes.push(node);
    }
}

/// Active immediate-mode 3D transform state captured by `RwIm3DTransform`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Im3dState {
    /// Whether a transform block is currently open.
    pub active: bool,
    /// Guest VA of the vertex array passed to `RwIm3DTransform`.
    pub verts_va: u32,
    /// Number of vertices in the active batch.
    pub num_verts: u32,
    /// Guest VA of the local-to-world matrix (`RwMatrix`), or `0` for identity.
    pub ltm_va: u32,
    /// `RwIm3DTransformFlags` bitmask.
    pub flags: u32,
    /// Last primitive type submitted to `RwIm3DRenderIndexedPrimitive`.
    pub last_prim_type: u32,
    /// Last index buffer guest VA submitted.
    pub last_indices_va: u32,
    /// Last index count submitted.
    pub last_num_indices: u32,
    /// Total indexed primitive draw calls recorded.
    pub draw_count: u32,
}

/// Shared state for `b3_rw_shim::pipe_core` shims.
pub struct PipeCoreState {
    /// Live pipelines indexed by guest VA handle.
    pub pipelines: HashMap<u32, RxPipeline>,
    /// Current immediate-mode 3D batch state.
    pub im3d: Im3dState,
    /// Total number of node bodies invoked across all pipeline executions.
    pub nodes_executed: u32,
    /// Optional Xbox pipeline context used when forwarding Im3D draws.
    pub xbox_ctx: Option<Arc<PipeXboxContext>>,
    next_va: u32,
}

impl Default for PipeCoreState {
    fn default() -> Self {
        Self::new()
    }
}

impl PipeCoreState {
    /// Creates an empty [`PipeCoreState`].
    pub fn new() -> Self {
        Self {
            pipelines: HashMap::new(),
            im3d: Im3dState::default(),
            nodes_executed: 0,
            xbox_ctx: None,
            next_va: PIPE_HANDLE_BASE,
        }
    }

    /// Allocates a deterministic 16-byte-aligned synthetic handle VA.
    pub fn alloc_handle(&mut self, size: u32) -> u32 {
        let aligned = (size.max(16) + 15) & !15;
        let va = self.next_va;
        self.next_va = self.next_va.wrapping_add(aligned);
        va
    }

    /// Attaches an optional [`PipeXboxContext`] for Im3D forwarding.
    pub fn set_xbox_context(&mut self, ctx: Arc<PipeXboxContext>) {
        self.xbox_ctx = Some(ctx);
    }
}

/// Executes every node in `nodes` in order by invoking each node's
/// `node_body_va` handler directly via `dispatch.call`.
///
/// Each node receives Cdecl arguments `(node_index, data_va, private_data_va)`.
/// If a node body returns `0`, execution stops early matching PowerPipe semantics.
/// Returns the number of nodes executed.
pub fn execute_pipeline_nodes(
    cpu: &mut CpuContext,
    mem: &GuestMemory,
    dispatch: &DispatchTable,
    nodes: &[RxPipelineNode],
    data_va: u32,
) -> Result<u32, ExecTrap> {
    let mut executed = 0u32;
    for (idx, node) in nodes.iter().enumerate() {
        if node.node_body_va == 0 {
            continue;
        }
        let args = [idx as u32, data_va, node.private_data_va];
        let saved_eip = cpu.eip;
        push_args_for_abi(cpu, mem, Abi::Cdecl, &args)?;
        cpu.push32(mem, SENTINEL_RETURN_VA)?;
        cpu.eip = node.node_body_va;

        let res = dispatch.call(cpu, mem, node.node_body_va);
        if res.is_ok() {
            let cleanup = (args.len() as u32).wrapping_mul(4);
            cpu.esp = cpu.esp.wrapping_add(cleanup);
        }
        cpu.eip = saved_eip;
        res?;

        executed = executed.saturating_add(1);
        if cpu.eax == 0 {
            break;
        }
    }
    Ok(executed)
}

/// Registers all `rw::pipe_core::*` shims into `table` with a fresh [`PipeCoreState`].
pub fn register_all(table: &mut DispatchTable) {
    let state = Arc::new(Mutex::new(PipeCoreState::new()));
    register_all_with_state(table, state);
}

/// Registers all `rw::pipe_core::*` shims into `table` sharing `state`.
pub fn register_all_with_state(table: &mut DispatchTable, state: Arc<Mutex<PipeCoreState>>) {
    // RxPipelineCreate() -> pipe_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::pipe_core::RxPipelineCreate",
            Arc::new(move |cpu, mem, _dispatch| {
                let handle = {
                    let mut guard = state.lock().expect("PipeCoreState mutex poisoned");
                    let handle = guard.alloc_handle(0x40);
                    guard.pipelines.insert(handle, RxPipeline::new(handle));
                    handle
                };
                mem.write_bytes(handle, &[0u8; 16])?;
                return_with_abi(cpu, mem, Abi::Cdecl, handle)?;
                Ok(())
            }),
        );
    }

    // RxPipelineDestroy(pipe_va) -> bool
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::pipe_core::RxPipelineDestroy",
            Arc::new(move |cpu, mem, _dispatch| {
                let pipe_va = read_stack_arg(cpu, mem, 0)?;
                let removed = {
                    let mut guard = state.lock().expect("PipeCoreState mutex poisoned");
                    guard.pipelines.remove(&pipe_va).is_some()
                };
                return_with_abi(cpu, mem, Abi::Cdecl, u32::from(removed))?;
                Ok(())
            }),
        );
    }

    // RxPipelineAddNode(pipe_va, node_body_va, private_data_va) -> pipe_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::pipe_core::RxPipelineAddNode",
            Arc::new(move |cpu, mem, _dispatch| {
                let pipe_va = read_stack_arg(cpu, mem, 0)?;
                let node_body_va = read_stack_arg(cpu, mem, 1)?;
                let private_data_va = read_stack_arg(cpu, mem, 2)?;
                let node_count = {
                    let mut guard = state.lock().expect("PipeCoreState mutex poisoned");
                    guard.pipelines.get_mut(&pipe_va).map(|pipe| {
                        let idx = pipe.nodes.len();
                        pipe.push_node(RxPipelineNode::new(
                            format!("node_{idx}"),
                            node_body_va,
                            private_data_va,
                        ));
                        pipe.nodes.len() as u32
                    })
                };
                if let Some(count) = node_count {
                    mem.write_u32(pipe_va, count)?;
                }
                return_with_abi(cpu, mem, Abi::Cdecl, pipe_va)?;
                Ok(())
            }),
        );
    }

    // RxPipelineExecute(pipe_va, data_va) -> pipe_va (0 if pipeline not found)
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::pipe_core::RxPipelineExecute",
            Arc::new(move |cpu, mem, dispatch| {
                let pipe_va = read_stack_arg(cpu, mem, 0)?;
                let data_va = read_stack_arg(cpu, mem, 1)?;
                let nodes = {
                    let mut guard = state.lock().expect("PipeCoreState mutex poisoned");
                    guard.pipelines.get_mut(&pipe_va).map(|pipe| {
                        pipe.execution_count = pipe.execution_count.saturating_add(1);
                        pipe.nodes.clone()
                    })
                };
                let result = if let Some(nodes) = nodes {
                    let executed = execute_pipeline_nodes(cpu, mem, dispatch, &nodes, data_va)?;
                    let mut guard = state.lock().expect("PipeCoreState mutex poisoned");
                    guard.nodes_executed = guard.nodes_executed.saturating_add(executed);
                    pipe_va
                } else {
                    0
                };
                return_with_abi(cpu, mem, Abi::Cdecl, result)?;
                Ok(())
            }),
        );
    }

    // RwIm3DTransform(verts_va, num_verts, ltm_va, flags) -> verts_va
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::pipe_core::RwIm3DTransform",
            Arc::new(move |cpu, mem, _dispatch| {
                let verts_va = read_stack_arg(cpu, mem, 0)?;
                let num_verts = read_stack_arg(cpu, mem, 1)?;
                let ltm_va = read_stack_arg(cpu, mem, 2)?;
                let flags = read_stack_arg(cpu, mem, 3)?;
                let ok = verts_va != 0 && num_verts > 0;
                if ok {
                    let mut guard = state.lock().expect("PipeCoreState mutex poisoned");
                    guard.im3d.active = true;
                    guard.im3d.verts_va = verts_va;
                    guard.im3d.num_verts = num_verts;
                    guard.im3d.ltm_va = ltm_va;
                    guard.im3d.flags = flags;
                }
                let retval = if ok { verts_va } else { 0 };
                return_with_abi(cpu, mem, Abi::Cdecl, retval)?;
                Ok(())
            }),
        );
    }

    // RwIm3DRenderIndexedPrimitive(prim_type, indices_va, num_indices) -> bool
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::pipe_core::RwIm3DRenderIndexedPrimitive",
            Arc::new(move |cpu, mem, _dispatch| {
                let prim_type = read_stack_arg(cpu, mem, 0)?;
                let indices_va = read_stack_arg(cpu, mem, 1)?;
                let num_indices = read_stack_arg(cpu, mem, 2)?;
                let ok = {
                    let mut guard = state.lock().expect("PipeCoreState mutex poisoned");
                    if guard.im3d.active && indices_va != 0 && num_indices > 0 {
                        guard.im3d.last_prim_type = prim_type;
                        guard.im3d.last_indices_va = indices_va;
                        guard.im3d.last_num_indices = num_indices;
                        guard.im3d.draw_count = guard.im3d.draw_count.saturating_add(1);
                        true
                    } else {
                        false
                    }
                };
                return_with_abi(cpu, mem, Abi::Cdecl, u32::from(ok))?;
                Ok(())
            }),
        );
    }

    // RwIm3DEnd() -> bool
    {
        let state = Arc::clone(&state);
        table.register_native_symbol(
            "rw::pipe_core::RwIm3DEnd",
            Arc::new(move |cpu, mem, _dispatch| {
                let mut guard = state.lock().expect("PipeCoreState mutex poisoned");
                let was_active = guard.im3d.active;
                guard.im3d.active = false;
                drop(guard);
                return_with_abi(cpu, mem, Abi::Cdecl, u32::from(was_active))?;
                Ok(())
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{
        RW_FRAME_RECORD_SIZE, RW_ID_ATOMIC, RW_ID_CLUMP, RW_ID_FRAMELIST, RW_ID_GEOMETRY,
        RW_ID_GEOMETRYLIST, RW_ID_MATERIAL, RW_ID_MATLIST, RW_ID_STRUCT, RwChunkHeader,
        RwFrameRecord, WorldState, register_all_with_state as register_world_with_state,
    };

    fn make_chunk(chunk_type: u32, payload: &[u8]) -> Vec<u8> {
        let header = RwChunkHeader {
            chunk_type,
            chunk_size: payload.len() as u32,
            library_id: 0x1803_FFFF,
        };
        let mut out = Vec::with_capacity(12 + payload.len());
        out.extend_from_slice(&header.to_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn build_test_clump_stream() -> Vec<u8> {
        // Clump struct: 2 atomics, 0 lights, 0 cameras.
        let mut clump_struct_payload = Vec::new();
        clump_struct_payload.extend_from_slice(&2u32.to_le_bytes());
        clump_struct_payload.extend_from_slice(&0u32.to_le_bytes());
        clump_struct_payload.extend_from_slice(&0u32.to_le_bytes());
        let clump_struct = make_chunk(RW_ID_STRUCT, &clump_struct_payload);

        // FrameList: 2 frames.
        let mut fl_struct_payload = Vec::with_capacity(4 + 2 * RW_FRAME_RECORD_SIZE);
        fl_struct_payload.extend_from_slice(&2u32.to_le_bytes());
        fl_struct_payload.extend_from_slice(&RwFrameRecord::default().to_bytes());
        fl_struct_payload.extend_from_slice(
            &RwFrameRecord {
                parent_index: 0,
                pos: [1.0, 2.0, 3.0],
                ..RwFrameRecord::default()
            }
            .to_bytes(),
        );
        let framelist = make_chunk(RW_ID_FRAMELIST, &make_chunk(RW_ID_STRUCT, &fl_struct_payload));

        // Material + MatList.
        let mut mat_struct_payload = [0u8; 28];
        mat_struct_payload[4..8].copy_from_slice(&[200, 100, 50, 255]);
        mat_struct_payload[16..20].copy_from_slice(&1.0f32.to_le_bytes());
        mat_struct_payload[24..28].copy_from_slice(&1.0f32.to_le_bytes());
        let mat_chunk = make_chunk(RW_ID_MATERIAL, &make_chunk(RW_ID_STRUCT, &mat_struct_payload));
        let mut matlist_struct_payload = Vec::new();
        matlist_struct_payload.extend_from_slice(&1u32.to_le_bytes());
        matlist_struct_payload.extend_from_slice(&(-1i32).to_le_bytes());
        let mut matlist_body = make_chunk(RW_ID_STRUCT, &matlist_struct_payload);
        matlist_body.extend_from_slice(&mat_chunk);
        let matlist = make_chunk(RW_ID_MATLIST, &matlist_body);

        // Geometry + GeometryList.
        let mut geom_struct_payload = [0u8; 28];
        geom_struct_payload[0..4].copy_from_slice(&0x0016u32.to_le_bytes());
        geom_struct_payload[4..8].copy_from_slice(&1u32.to_le_bytes());
        geom_struct_payload[8..12].copy_from_slice(&3u32.to_le_bytes());
        geom_struct_payload[12..16].copy_from_slice(&1u32.to_le_bytes());
        let mut geom_body = make_chunk(RW_ID_STRUCT, &geom_struct_payload);
        geom_body.extend_from_slice(&matlist);
        let geom_chunk = make_chunk(RW_ID_GEOMETRY, &geom_body);

        let mut gl_body = make_chunk(RW_ID_STRUCT, &1u32.to_le_bytes());
        gl_body.extend_from_slice(&geom_chunk);
        let geomlist = make_chunk(RW_ID_GEOMETRYLIST, &gl_body);

        // 2 Atomic chunks referencing frames 0 and 1, geometry 0.
        let make_atomic = |frame_idx: u32, geom_idx: u32| -> Vec<u8> {
            let mut body = [0u8; 16];
            body[0..4].copy_from_slice(&frame_idx.to_le_bytes());
            body[4..8].copy_from_slice(&geom_idx.to_le_bytes());
            body[8..12].copy_from_slice(&0x05u32.to_le_bytes());
            make_chunk(RW_ID_ATOMIC, &make_chunk(RW_ID_STRUCT, &body))
        };

        let mut clump_body = Vec::new();
        clump_body.extend_from_slice(&clump_struct);
        clump_body.extend_from_slice(&framelist);
        clump_body.extend_from_slice(&geomlist);
        clump_body.extend_from_slice(&make_atomic(0, 0));
        clump_body.extend_from_slice(&make_atomic(1, 0));
        make_chunk(RW_ID_CLUMP, &clump_body)
    }

    #[test]
    fn rp_clump_stream_read_and_pipeline_execute_render_atomics_end_to_end() {
        let mem = GuestMemory::new();
        let mut table = DispatchTable::new();

        let world_state = Arc::new(Mutex::new(WorldState::new()));
        let pipe_state = Arc::new(Mutex::new(PipeCoreState::new()));
        register_world_with_state(&mut table, Arc::clone(&world_state));
        register_all_with_state(&mut table, Arc::clone(&pipe_state));

        let trace: Arc<Mutex<Vec<(String, u32, u32)>>> = Arc::new(Mutex::new(Vec::new()));
        for node_name in ["InstanceNode", "SubmitNode"] {
            let trace_clone = Arc::clone(&trace);
            let label = node_name.to_string();
            table.register_native_symbol(
                format!("test::pipe::{node_name}"),
                Arc::new(move |cpu, mem, _dispatch| {
                    let data_va = read_stack_arg(cpu, mem, 1)?;
                    let priv_va = read_stack_arg(cpu, mem, 2)?;
                    trace_clone
                        .lock()
                        .expect("trace mutex poisoned")
                        .push((label.clone(), data_va, priv_va));
                    return_with_abi(cpu, mem, Abi::Cdecl, 1)?;
                    Ok(())
                }),
            );
        }

        let world_attach = table.alloc_synthetic_thunk("rw::world::RpWorldPluginAttach");
        let world_create = table.alloc_synthetic_thunk("rw::world::RpWorldCreate");
        let world_add_clump = table.alloc_synthetic_thunk("rw::world::RpWorldAddClump");
        let clump_stream_read = table.alloc_synthetic_thunk("rw::world::RpClumpStreamRead");
        let atomic_set_pipe = table.alloc_synthetic_thunk("rw::world::RpAtomicSetPipeline");
        let clump_for_all = table.alloc_synthetic_thunk("rw::world::RpClumpForAllAtomics");
        let pipe_create = table.alloc_synthetic_thunk("rw::pipe_core::RxPipelineCreate");
        let pipe_add_node = table.alloc_synthetic_thunk("rw::pipe_core::RxPipelineAddNode");
        let pipe_execute = table.alloc_synthetic_thunk("rw::pipe_core::RxPipelineExecute");
        let node_instance = table.alloc_synthetic_thunk("test::pipe::InstanceNode");
        let node_submit = table.alloc_synthetic_thunk("test::pipe::SubmitNode");
        let im3d_transform = table.alloc_synthetic_thunk("rw::pipe_core::RwIm3DTransform");
        let im3d_render = table.alloc_synthetic_thunk("rw::pipe_core::RwIm3DRenderIndexedPrimitive");
        let im3d_end = table.alloc_synthetic_thunk("rw::pipe_core::RwIm3DEnd");

        table.register_native_symbol(
            "test::render_atomic_cb",
            Arc::new(move |cpu, mem, dispatch| {
                let atomic_va = read_stack_arg(cpu, mem, 0)?;
                let pipe_va = read_stack_arg(cpu, mem, 1)?;
                dispatch.call_guest(cpu, mem, Abi::Cdecl, pipe_execute, &[pipe_va, atomic_va])?;
                return_with_abi(cpu, mem, Abi::Cdecl, atomic_va)?;
                Ok(())
            }),
        );
        let render_cb = table.alloc_synthetic_thunk("test::render_atomic_cb");

        let stream_va = 0x0020_0000;
        let stream_bytes = build_test_clump_stream();
        mem.write_bytes(stream_va, &stream_bytes).unwrap();

        let mut ctx = CpuContext::new(0x0010_0000, 0x0030_0000);

        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, world_attach, &[])
                .unwrap(),
            1
        );
        let world_va = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, world_create, &[0])
            .unwrap();
        assert_ne!(world_va, 0);

        let clump_va = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, clump_stream_read, &[stream_va])
            .unwrap();
        assert_ne!(clump_va, 0);

        let atomic_vas = {
            let ws = world_state.lock().unwrap();
            let clump = ws.clumps.get(&clump_va).expect("clump inserted");
            assert_eq!(clump.frames.len(), 2);
            assert_eq!(clump.geometry_vas.len(), 1);
            assert_eq!(clump.atomic_vas.len(), 2);
            let geom = ws.geometries.get(&clump.geometry_vas[0]).expect("geom inserted");
            assert_eq!(geom.header.num_vertices, 3);
            assert_eq!(geom.header.num_triangles, 1);
            assert_eq!(geom.mat_list.materials.len(), 1);
            assert_eq!(geom.mat_list.materials[0].color.r, 200);
            clump.atomic_vas.clone()
        };

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Cdecl,
                world_add_clump,
                &[world_va, clump_va],
            )
            .unwrap();

        let pipe_va = table
            .call_guest(&mut ctx, &mem, Abi::Cdecl, pipe_create, &[])
            .unwrap();
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Cdecl,
                pipe_add_node,
                &[pipe_va, node_instance, 0x1111],
            )
            .unwrap();
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Cdecl,
                pipe_add_node,
                &[pipe_va, node_submit, 0x2222],
            )
            .unwrap();

        for &atomic_va in &atomic_vas {
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Cdecl,
                    atomic_set_pipe,
                    &[atomic_va, pipe_va],
                )
                .unwrap();
        }

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Cdecl,
                clump_for_all,
                &[clump_va, render_cb, pipe_va],
            )
            .unwrap();

        let recorded = trace.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                ("InstanceNode".to_string(), atomic_vas[0], 0x1111),
                ("SubmitNode".to_string(), atomic_vas[0], 0x2222),
                ("InstanceNode".to_string(), atomic_vas[1], 0x1111),
                ("SubmitNode".to_string(), atomic_vas[1], 0x2222),
            ]
        );
        assert_eq!(pipe_state.lock().unwrap().nodes_executed, 4);

        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Cdecl,
                    im3d_transform,
                    &[0x0021_0000, 3, 0, 0x01]
                )
                .unwrap(),
            0x0021_0000
        );
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Cdecl,
                    im3d_render,
                    &[3, 0x0021_1000, 3]
                )
                .unwrap(),
            1
        );
        assert_eq!(
            table
                .call_guest(&mut ctx, &mem, Abi::Cdecl, im3d_end, &[])
                .unwrap(),
            1
        );
        assert_eq!(pipe_state.lock().unwrap().im3d.draw_count, 1);
    }
}
