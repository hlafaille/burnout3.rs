//! RenderWare 3.6 Plugin Toolkit binary stream extensions (`batkbin`).

use std::sync::{Arc, Mutex};

use b3_runtime::{
    Abi, CpuContext, DispatchTable, ExecTrap, GuestMemory, MemFault, read_stack_arg,
    return_with_abi,
};

use super::babinary::{RW_CHUNK_HEADER_SIZE, RW_ID_EXTENSION, read_chunk_header};
use super::bastream::{RwStreamState, rw_stream_skip};
use super::batkreg::{RwPluginEntry, RwPluginRegistry};

/// Attaches stream callbacks (`readCB`, `writeCB`, `getSizeCB`) to an existing plugin entry.
pub fn register_plugin_stream(
    registry: &mut RwPluginRegistry,
    plugin_id: u32,
    read_cb: u32,
    write_cb: u32,
    get_size_cb: u32,
) -> Option<u32> {
    let entry = registry.find_entry_mut(plugin_id)?;
    entry.read_cb = read_cb;
    entry.write_cb = write_cb;
    entry.get_size_cb = get_size_cb;
    Some(entry.offset)
}

/// Attaches stream callbacks and synchronizes the mirrored guest `RwPluginRegEntry` list.
pub fn register_plugin_stream_mirror(
    registry: &mut RwPluginRegistry,
    mem: &GuestMemory,
    plugin_id: u32,
    read_cb: u32,
    write_cb: u32,
    get_size_cb: u32,
) -> Result<Option<u32>, MemFault> {
    let offset = register_plugin_stream(registry, plugin_id, read_cb, write_cb, get_size_cb);
    if offset.is_some() {
        registry.sync_to_guest(mem)?;
    }
    Ok(offset)
}

/// Reads an `rwID_EXTENSION` chunk and dispatches matching plugin `read_cb` callbacks via `dispatch.call_guest`.
///
/// Each matched plugin callback is invoked with Cdecl arguments:
/// `(stream_va, chunk_length, object_va, entry.offset, entry.size)`.
pub fn read_data_chunks(
    entries: &[RwPluginEntry],
    stream_state: &Arc<Mutex<RwStreamState>>,
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    dispatch: &DispatchTable,
    stream_va: u32,
    object_va: u32,
) -> Result<u32, ExecTrap> {
    let Some(ext_header) = read_chunk_header(stream_state, ctx, mem, dispatch, stream_va)? else {
        return Ok(0);
    };
    if ext_header.chunk_type != RW_ID_EXTENSION {
        rw_stream_skip(
            stream_state,
            ctx,
            mem,
            dispatch,
            stream_va,
            ext_header.length,
        )?;
        return Ok(0);
    }

    let mut remaining = ext_header.length;
    while remaining >= RW_CHUNK_HEADER_SIZE {
        let Some(child) = read_chunk_header(stream_state, ctx, mem, dispatch, stream_va)? else {
            return Ok(0);
        };
        remaining = remaining.saturating_sub(RW_CHUNK_HEADER_SIZE);
        let child_len = child.length.min(remaining);

        if let Some(entry) = entries.iter().find(|e| e.plugin_id == child.chunk_type) {
            if entry.read_cb != 0 {
                dispatch.call_guest(
                    ctx,
                    mem,
                    Abi::Cdecl,
                    entry.read_cb,
                    &[stream_va, child_len, object_va, entry.offset, entry.size],
                )?;
            } else {
                rw_stream_skip(stream_state, ctx, mem, dispatch, stream_va, child_len)?;
            }
        } else {
            rw_stream_skip(stream_state, ctx, mem, dispatch, stream_va, child_len)?;
        }

        remaining = remaining.saturating_sub(child_len);
    }

    Ok(1)
}

/// Registers `rw::plcore::RwPluginRegistryAddPluginStream` and `rw::plcore::RwPluginRegistryReadDataChunks`.
pub fn register(
    table: &mut DispatchTable,
    registry: Arc<Mutex<RwPluginRegistry>>,
    stream_state: Arc<Mutex<RwStreamState>>,
) {
    let add_reg = Arc::clone(&registry);
    table.register_native_symbol(
        "rw::plcore::RwPluginRegistryAddPluginStream",
        Arc::new(move |ctx, mem, _table| {
            let plugin_id = read_stack_arg(ctx, mem, 0)?;
            let read_cb = read_stack_arg(ctx, mem, 1)?;
            let write_cb = read_stack_arg(ctx, mem, 2)?;
            let get_size_cb = read_stack_arg(ctx, mem, 3)?;
            let offset = add_reg
                .lock()
                .expect("RwPluginRegistry mutex poisoned")
                .find_entry_mut(plugin_id)
                .map(|e| {
                    e.read_cb = read_cb;
                    e.write_cb = write_cb;
                    e.get_size_cb = get_size_cb;
                    e.offset
                })
                .unwrap_or(0);
            if offset != 0 {
                add_reg
                    .lock()
                    .expect("RwPluginRegistry mutex poisoned")
                    .sync_to_guest(mem)?;
            }
            return_with_abi(ctx, mem, Abi::Cdecl, offset)?;
            Ok(())
        }),
    );

    let read_reg = Arc::clone(&registry);
    table.register_native_symbol(
        "rw::plcore::RwPluginRegistryReadDataChunks",
        Arc::new(move |ctx, mem, dispatch| {
            let stream_va = read_stack_arg(ctx, mem, 0)?;
            let object_va = read_stack_arg(ctx, mem, 1)?;
            let entries = read_reg
                .lock()
                .expect("RwPluginRegistry mutex poisoned")
                .entries
                .clone();
            let res = read_data_chunks(
                &entries,
                &stream_state,
                ctx,
                mem,
                dispatch,
                stream_va,
                object_va,
            )?;
            return_with_abi(ctx, mem, Abi::Cdecl, res)?;
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plcore::babinary::{RW_ID_EXTENSION, decode_rw_library_id};
    use crate::plcore::bastream::{
        RwStreamAccessType, RwStreamState, RwStreamType, rw_stream_close, rw_stream_open,
        rw_stream_read,
    };
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    const CRITERION_PLUGIN_ID: u32 = 0x00C0_FFEE;
    const RW36_LIB_ID: u32 = 0x1803_FFFF;

    #[test]
    fn rw_stream_custom_and_plugin_registry_invoke_guest_criterion_callbacks() {
        // Verify RW 3.6 library ID version decoder.
        let (version, build_num) = decode_rw_library_id(RW36_LIB_ID);
        assert_eq!(version, 0x36003);
        assert_eq!(build_num, 0xFFFF);

        let mem = GuestMemory::new();
        let mut dispatch = DispatchTable::new();
        let stream_state = Arc::new(Mutex::new(RwStreamState::new()));
        let mut registry = RwPluginRegistry::new(0x40);

        // Guest callback virtual addresses.
        let ctor_cb_va = 0x0050_1000;
        let dtor_cb_va = 0x0050_1010;
        let read_cb_va = 0x0050_1020;
        let sfn_read_va = 0x0050_2000;
        let sfn_skip_va = 0x0050_2010;
        let sfn_close_va = 0x0050_2020;

        // Track invocations across reentrant guest callbacks.
        let ctor_called = Arc::new(AtomicBool::new(false));
        let dtor_called = Arc::new(AtomicBool::new(false));
        let read_cb_called = Arc::new(AtomicBool::new(false));
        let sfn_read_calls = Arc::new(AtomicU32::new(0));
        let sfn_close_called = Arc::new(AtomicBool::new(false));

        // 1. Register guest plugin constructor callback.
        let ctor_flag = Arc::clone(&ctor_called);
        dispatch.register_native_va(
            ctor_cb_va,
            "criterion::plugin_ctor",
            Arc::new(move |ctx, mem, _table| {
                let obj_va = read_stack_arg(ctx, mem, 0)?;
                let offset = read_stack_arg(ctx, mem, 1)?;
                let size = read_stack_arg(ctx, mem, 2)?;
                assert_eq!(offset, 0x40);
                assert_eq!(size, 0x20);
                mem.write_u32(obj_va.wrapping_add(offset), 0xB303_C0DE)?;
                ctor_flag.store(true, Ordering::SeqCst);
                return_with_abi(ctx, mem, Abi::Cdecl, obj_va)?;
                Ok(())
            }),
        );

        // 2. Register guest plugin destructor callback.
        let dtor_flag = Arc::clone(&dtor_called);
        dispatch.register_native_va(
            dtor_cb_va,
            "criterion::plugin_dtor",
            Arc::new(move |ctx, mem, _table| {
                let obj_va = read_stack_arg(ctx, mem, 0)?;
                let offset = read_stack_arg(ctx, mem, 1)?;
                mem.write_u32(obj_va.wrapping_add(offset), 0)?;
                dtor_flag.store(true, Ordering::SeqCst);
                return_with_abi(ctx, mem, Abi::Cdecl, obj_va)?;
                Ok(())
            }),
        );

        // 3. Register guest plugin stream-read callback (reentrantly calls rw_stream_read on custom stream).
        let read_flag = Arc::clone(&read_cb_called);
        let read_stream_state = Arc::clone(&stream_state);
        dispatch.register_native_va(
            read_cb_va,
            "criterion::plugin_read",
            Arc::new(move |ctx, mem, table| {
                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let length = read_stack_arg(ctx, mem, 1)?;
                let obj_va = read_stack_arg(ctx, mem, 2)?;
                let offset = read_stack_arg(ctx, mem, 3)?;
                let payload_dst = obj_va.wrapping_add(offset).wrapping_add(4);
                let got = rw_stream_read(
                    &read_stream_state,
                    ctx,
                    mem,
                    table,
                    stream_va,
                    payload_dst,
                    length,
                )?;
                assert_eq!(got, 4);
                read_flag.store(true, Ordering::SeqCst);
                return_with_abi(ctx, mem, Abi::Cdecl, stream_va)?;
                Ok(())
            }),
        );

        // 4. Build an rwID_EXTENSION chunk containing our Criterion plugin payload chunk in guest RAM.
        let payload_va = 0x0060_0000;
        let mut chunk_bytes = Vec::new();
        // Outer rwID_EXTENSION header: length = 12 (child hdr) + 4 (payload) = 16
        chunk_bytes.extend_from_slice(&RW_ID_EXTENSION.to_le_bytes());
        chunk_bytes.extend_from_slice(&16u32.to_le_bytes());
        chunk_bytes.extend_from_slice(&RW36_LIB_ID.to_le_bytes());
        // Child Criterion plugin header
        chunk_bytes.extend_from_slice(&CRITERION_PLUGIN_ID.to_le_bytes());
        chunk_bytes.extend_from_slice(&4u32.to_le_bytes());
        chunk_bytes.extend_from_slice(&RW36_LIB_ID.to_le_bytes());
        // Child payload
        chunk_bytes.extend_from_slice(&0xCAFE_BABEu32.to_le_bytes());
        mem.write_bytes(payload_va, &chunk_bytes).unwrap();

        // Backing descriptor struct for our guest rwSTREAMCUSTOM callbacks: { src_va, len, cursor }.
        let custom_data_va = 0x0060_1000;
        mem.write_u32(custom_data_va, payload_va).unwrap();
        mem.write_u32(custom_data_va + 4, chunk_bytes.len() as u32)
            .unwrap();
        mem.write_u32(custom_data_va + 8, 0).unwrap();

        // 5. Register guest rwSTREAMCUSTOM callbacks (sfnread / sfnskip / sfnclose).
        let read_counter = Arc::clone(&sfn_read_calls);
        dispatch.register_native_va(
            sfn_read_va,
            "criterion::custom_sfnread",
            Arc::new(move |ctx, mem, _table| {
                let data_va = read_stack_arg(ctx, mem, 0)?;
                let dst_va = read_stack_arg(ctx, mem, 1)?;
                let req_len = read_stack_arg(ctx, mem, 2)?;
                let src_base = mem.read_u32(data_va)?;
                let total_len = mem.read_u32(data_va + 4)?;
                let cursor = mem.read_u32(data_va + 8)?;
                let avail = total_len.saturating_sub(cursor);
                let n = req_len.min(avail);
                if n > 0 {
                    let mut tmp = vec![0u8; n as usize];
                    mem.read_bytes(src_base + cursor, &mut tmp)?;
                    mem.write_bytes(dst_va, &tmp)?;
                    mem.write_u32(data_va + 8, cursor + n)?;
                }
                read_counter.fetch_add(1, Ordering::SeqCst);
                return_with_abi(ctx, mem, Abi::Cdecl, n)?;
                Ok(())
            }),
        );

        dispatch.register_native_va(
            sfn_skip_va,
            "criterion::custom_sfnskip",
            Arc::new(|ctx, mem, _table| {
                let data_va = read_stack_arg(ctx, mem, 0)?;
                let offset = read_stack_arg(ctx, mem, 1)?;
                let total_len = mem.read_u32(data_va + 4)?;
                let cursor = mem.read_u32(data_va + 8)?;
                mem.write_u32(data_va + 8, cursor.saturating_add(offset).min(total_len))?;
                return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
                Ok(())
            }),
        );

        let close_flag = Arc::clone(&sfn_close_called);
        dispatch.register_native_va(
            sfn_close_va,
            "criterion::custom_sfnclose",
            Arc::new(move |ctx, mem, _table| {
                close_flag.store(true, Ordering::SeqCst);
                return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
                Ok(())
            }),
        );

        // Write RwStreamCustom descriptor into guest RAM.
        let custom_desc_va = 0x0060_2000;
        mem.write_u32(custom_desc_va + 0x00, sfn_close_va).unwrap();
        mem.write_u32(custom_desc_va + 0x04, sfn_read_va).unwrap();
        mem.write_u32(custom_desc_va + 0x08, 0).unwrap();
        mem.write_u32(custom_desc_va + 0x0C, sfn_skip_va).unwrap();
        mem.write_u32(custom_desc_va + 0x10, custom_data_va)
            .unwrap();

        // 6. Register plugin & stream callbacks and mirror the registry into guest RAM.
        let offset = registry
            .register_plugin_mirror(&mem, CRITERION_PLUGIN_ID, 0x20, ctor_cb_va, dtor_cb_va, 0)
            .unwrap();
        assert_eq!(offset, 0x40);
        assert_eq!(registry.size_of_struct(), 0x60);
        assert_eq!(mem.read_u32(registry.registry_va).unwrap(), 0x60);

        register_plugin_stream_mirror(&mut registry, &mem, CRITERION_PLUGIN_ID, read_cb_va, 0, 0)
            .unwrap()
            .expect("plugin entry registered");

        // Allocate base + plugin tail in guest RAM and invoke guest constructor.
        let obj_va = registry.alloc_object(&mem).unwrap();
        assert_ne!(obj_va, 0);

        let mut ctx = CpuContext::new(0x0070_0000, 0x0030_0000);
        registry
            .init_object(&mut ctx, &mem, &dispatch, obj_va)
            .unwrap();
        assert!(ctor_called.load(Ordering::SeqCst));
        assert_eq!(mem.read_u32(obj_va + 0x40).unwrap(), 0xB303_C0DE);

        // Open custom stream, read extension data chunks, verify guest callbacks fired.
        let stream_va = {
            let mut guard = stream_state.lock().unwrap();
            rw_stream_open(
                &mut guard,
                &mem,
                RwStreamType::Custom,
                RwStreamAccessType::Read,
                custom_desc_va,
            )
            .unwrap()
        };
        assert_ne!(stream_va, 0);

        let ok = read_data_chunks(
            &registry.entries,
            &stream_state,
            &mut ctx,
            &mem,
            &dispatch,
            stream_va,
            obj_va,
        )
        .unwrap();
        assert_eq!(ok, 1);
        assert!(read_cb_called.load(Ordering::SeqCst));
        assert!(sfn_read_calls.load(Ordering::SeqCst) >= 3);
        assert_eq!(mem.read_u32(obj_va + 0x44).unwrap(), 0xCAFE_BABE);

        // Close stream and deinitialize object, verifying destructor & sfnclose ran.
        assert_eq!(
            rw_stream_close(&stream_state, &mut ctx, &mem, &dispatch, stream_va, 0).unwrap(),
            1
        );
        assert!(sfn_close_called.load(Ordering::SeqCst));

        registry
            .deinit_object(&mut ctx, &mem, &dispatch, obj_va)
            .unwrap();
        assert!(dtor_called.load(Ordering::SeqCst));
        assert_eq!(mem.read_u32(obj_va + 0x40).unwrap(), 0);
    }
}
