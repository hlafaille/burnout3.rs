//! Xbox DirectSound device and global entry-point HLE shims.

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

use crate::mixer::{MIXER_SAMPLE_RATE, VoiceConfig};
use crate::{
    DS_OK, DSERR_INVALIDPARAM, DSERR_OUTOFMEMORY, DSoundHleState, StreamInfo,
    XMEDIAPACKET_STATUS_COMPLETED, read_wave_format,
};

/// Default audio quantum mixed per `DirectSoundDoWork` call (512 frames @ 48 kHz ≈ 10.67 ms).
pub const DEFAULT_MIX_QUANTUM_FRAMES: usize = 512;

/// Canonical synthetic handle returned for the primary `IDirectSound` instance.
pub const DIRECTSOUND_DEVICE_VA: u32 = 0x7E00_0000;

/// Allocates a new sound buffer voice from a guest `DSBUFFERDESC` VA and returns its handle.
pub(crate) fn create_sound_buffer_internal(
    state: &mut DSoundHleState,
    mem: &b3_runtime::GuestMemory,
    desc_va: u32,
) -> Result<u32, u32> {
    let mut cfg = VoiceConfig::default();
    let mut format_tag = 1u16;
    let mut bits_per_sample = 16u16;
    let mut byte_length = 0u32;

    if desc_va != 0 {
        let _dw_size = mem.read_u32(desc_va).map_err(|_| DSERR_INVALIDPARAM)?;
        byte_length = mem.read_u32(desc_va.wrapping_add(0x08)).unwrap_or(0);
        let wfx_va = mem.read_u32(desc_va.wrapping_add(0x0C)).unwrap_or(0);
        if wfx_va != 0
            && let Ok(fmt) = read_wave_format(mem, wfx_va)
        {
            format_tag = fmt.format_tag;
            bits_per_sample = fmt.bits_per_sample;
            cfg.channels = fmt.channels.max(1) as usize;
            cfg.sample_rate = fmt.sample_rate.max(1);
        }
    }

    let Some(voice_id) = state.mixer.alloc_voice(cfg.clone()) else {
        return Err(DSERR_OUTOFMEMORY);
    };
    let handle_va = state.alloc_handle();
    state.buffers.insert(handle_va, voice_id);
    state.buffer_meta.insert(
        handle_va,
        crate::BufferMeta {
            voice_id,
            format_tag,
            channels: cfg.channels,
            sample_rate: cfg.sample_rate,
            bits_per_sample,
            data_va: 0,
            data_size: byte_length,
            play_start: 0,
            play_length: byte_length,
            loop_start: 0,
            loop_length: 0,
            volume_mb: 0,
            headroom_mb: 0,
            looping: false,
            locked_va: 0,
            locked_size: 0,
        },
    );
    Ok(handle_va)
}

/// Allocates a new sound stream voice from a guest `DSSTREAMDESC` VA and returns its handle.
pub(crate) fn create_sound_stream_internal(
    state: &mut DSoundHleState,
    mem: &b3_runtime::GuestMemory,
    desc_va: u32,
) -> Result<u32, u32> {
    let mut cfg = VoiceConfig::default();
    let mut format_tag = 1u16;
    let mut bits_per_sample = 16u16;
    let mut callback_va = 0u32;
    let mut context = 0u32;

    if desc_va != 0 {
        let _dw_flags = mem.read_u32(desc_va).map_err(|_| DSERR_INVALIDPARAM)?;
        let _max_packets = mem.read_u32(desc_va.wrapping_add(0x04)).unwrap_or(0);
        let wfx_va = mem.read_u32(desc_va.wrapping_add(0x08)).unwrap_or(0);
        callback_va = mem.read_u32(desc_va.wrapping_add(0x0C)).unwrap_or(0);
        context = mem.read_u32(desc_va.wrapping_add(0x10)).unwrap_or(0);

        if wfx_va != 0
            && let Ok(fmt) = read_wave_format(mem, wfx_va)
        {
            format_tag = fmt.format_tag;
            bits_per_sample = fmt.bits_per_sample;
            cfg.channels = fmt.channels.max(1) as usize;
            cfg.sample_rate = fmt.sample_rate.max(1);
        }
    }

    let Some(voice_id) = state.mixer.alloc_voice(cfg.clone()) else {
        return Err(DSERR_OUTOFMEMORY);
    };
    let handle_va = state.alloc_handle();
    const STREAM_VTBL_VA: u32 = 0x7E00_0040;
    mem.set_permissions(
        0x7E00_0000,
        0x0001_0000,
        b3_runtime::PagePerm::READ | b3_runtime::PagePerm::WRITE,
    );
    for (i, &thunk_va) in state.stream_vtbl_entries.iter().enumerate() {
        let _ = mem.write_u32(STREAM_VTBL_VA.wrapping_add((i as u32) * 4), thunk_va);
    }
    let _ = mem.write_u32(handle_va, STREAM_VTBL_VA);
    state.streams.insert(
        handle_va,
        StreamInfo {
            voice_id,
            format_tag,
            channels: cfg.channels,
            sample_rate: cfg.sample_rate,
            bits_per_sample,
            callback_va,
            context,
            volume_mb: 0,
            headroom_mb: 0,
            paused: false,
            total_submitted_frames: 0,
        },
    );
    Ok(handle_va)
}

/// Registers all Xbox DirectSound device and global entry points.
pub fn register(table: &mut DispatchTable, state: &Arc<Mutex<DSoundHleState>>) {
    // HRESULT DirectSoundCreate(LPGUID pGuid, LPDIRECTSOUND *ppDSound, LPUNKNOWN pUnk)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::DirectSoundCreate",
            Arc::new(move |ctx, mem, _table| {
                let pp_dsound = read_stack_arg(ctx, mem, 1)?;
                let mut guard = st.lock().unwrap();
                guard.device_refcount = guard.device_refcount.saturating_add(1);
                if pp_dsound != 0 {
                    mem.write_u32(pp_dsound, DIRECTSOUND_DEVICE_VA)?;
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // VOID DirectSoundDoWork(void)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::DirectSoundDoWork",
            Arc::new(move |ctx, mem, dispatch| {
                let (mix_buf, sink, completed) = {
                    let mut guard = st.lock().unwrap();
                    let frames = guard.mix_quantum_frames.max(1);
                    let mut buf = Vec::with_capacity(frames * 2);
                    guard.mixer.mix_stereo_f32(frames, &mut buf);
                    guard.sample_clock = guard.sample_clock.wrapping_add(frames as u64);

                    let mut still_pending = Vec::with_capacity(guard.pending_packets.len());
                    let mut retired = Vec::new();
                    let pending = std::mem::take(&mut guard.pending_packets);
                    for pkt in pending {
                        let paused = guard
                            .streams
                            .get(&pkt.stream_va)
                            .is_some_and(|info| info.paused);
                        let consumed = guard.mixer.voice_frames_consumed(pkt.voice_id);
                        if !paused && (consumed >= pkt.end_frame || !guard.mixer.voice_is_playing(pkt.voice_id)) {
                            let stream_ctx = guard
                                .streams
                                .get(&pkt.stream_va)
                                .map_or(0, |info| info.context);
                            let fallback_cb = guard
                                .streams
                                .get(&pkt.stream_va)
                                .map_or(0, |info| info.callback_va);
                            let cb = if pkt.callback_va != 0 {
                                pkt.callback_va
                            } else {
                                fallback_cb
                            };
                            retired.push((pkt, stream_ctx, cb));
                        } else {
                            still_pending.push(pkt);
                        }
                    }
                    guard.pending_packets = still_pending;
                    (buf, Arc::clone(&guard.sink), retired)
                };

                // Push outside the state lock to avoid holding mutex across host sink calls.
                sink.push_stereo_f32(&mix_buf);

                // Retire completed packets and invoke guest callbacks outside the state lock
                // so callbacks may reentrantly call stream/buffer APIs without deadlocking.
                for (pkt, stream_ctx, callback_va) in completed {
                    if pkt.completed_size_va != 0 {
                        mem.write_u32(pkt.completed_size_va, pkt.max_size)?;
                    }
                    if pkt.status_va != 0 {
                        mem.write_u32(pkt.status_va, XMEDIAPACKET_STATUS_COMPLETED)?;
                    }
                    if callback_va != 0 {
                        dispatch.call_guest(
                            ctx,
                            mem,
                            Abi::Stdcall { stack_bytes: 12 },
                            callback_va,
                            &[stream_ctx, pkt.context, XMEDIAPACKET_STATUS_COMPLETED],
                        )?;
                    }
                }

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 0 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT DirectSoundCreateBuffer(LPCDSBUFFERDESC pdsbd, LPDIRECTSOUNDBUFFER *ppBuffer)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::DirectSoundCreateBuffer",
            Arc::new(move |ctx, mem, _table| {
                let desc_va = read_stack_arg(ctx, mem, 0)?;
                let pp_buf = read_stack_arg(ctx, mem, 1)?;
                let res = {
                    let mut guard = st.lock().unwrap();
                    create_sound_buffer_internal(&mut guard, mem, desc_va)
                };
                static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let n = CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if n < 10 {
                    eprintln!("TRACE dsound::CreateSoundBuffer(#{n}) desc={desc_va:#010X} pp_buf={pp_buf:#010X} -> {res:#x?}");
                }
                match res {
                    Ok(handle) => {
                        if pp_buf != 0 {
                            mem.write_u32(pp_buf, handle)?;
                        }
                        return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                    }
                    Err(hr) => {
                        return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, hr)?;
                    }
                }
                Ok(())
            }),
        );
    }

    // HRESULT DirectSoundCreateStream(LPCDSSTREAMDESC pdssd, LPDIRECTSOUNDSTREAM *ppStream)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::DirectSoundCreateStream",
            Arc::new(move |ctx, mem, _table| {
                let desc_va = read_stack_arg(ctx, mem, 0)?;
                let pp_stream = read_stack_arg(ctx, mem, 1)?;
                let res = {
                    let mut guard = st.lock().unwrap();
                    create_sound_stream_internal(&mut guard, mem, desc_va)
                };
                match res {
                    Ok(handle) => {
                        if pp_stream != 0 {
                            mem.write_u32(pp_stream, handle)?;
                        }
                        return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                    }
                    Err(hr) => {
                        return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, hr)?;
                    }
                }
                Ok(())
            }),
        );
    }

    // ULONG IDirectSound_AddRef(LPDIRECTSOUND pDSound)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSound_AddRef",
            Arc::new(move |ctx, mem, _table| {
                let mut guard = st.lock().unwrap();
                guard.device_refcount = guard.device_refcount.saturating_add(1);
                let count = guard.device_refcount;
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, count)?;
                Ok(())
            }),
        );
    }

    // ULONG IDirectSound_Release(LPDIRECTSOUND pDSound)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSound_Release",
            Arc::new(move |ctx, mem, _table| {
                let mut guard = st.lock().unwrap();
                guard.device_refcount = guard.device_refcount.saturating_sub(1);
                let count = guard.device_refcount;
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, count)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSound_CreateSoundBuffer(pDS, pdsbd, ppBuffer, pUnk)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSound_CreateSoundBuffer",
            Arc::new(move |ctx, mem, _table| {
                let desc_va = read_stack_arg(ctx, mem, 1)?;
                let pp_buf = read_stack_arg(ctx, mem, 2)?;
                let res = {
                    let mut guard = st.lock().unwrap();
                    create_sound_buffer_internal(&mut guard, mem, desc_va)
                };
                static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let n = CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if n < 10 {
                    eprintln!("TRACE dsound::CreateSoundBuffer(#{n}) desc={desc_va:#010X} pp_buf={pp_buf:#010X} -> {res:#x?}");
                }
                match res {
                    Ok(handle) => {
                        if pp_buf != 0 {
                            mem.write_u32(pp_buf, handle)?;
                        }
                        return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, DS_OK)?;
                    }
                    Err(hr) => {
                        return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, hr)?;
                    }
                }
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSound_CreateSoundStream(pDS, pdssd, ppStream, pUnk)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSound_CreateSoundStream",
            Arc::new(move |ctx, mem, _table| {
                let desc_va = read_stack_arg(ctx, mem, 1)?;
                let pp_stream = read_stack_arg(ctx, mem, 2)?;
                let res = {
                    let mut guard = st.lock().unwrap();
                    create_sound_stream_internal(&mut guard, mem, desc_va)
                };
                match res {
                    Ok(handle) => {
                        if pp_stream != 0 {
                            mem.write_u32(pp_stream, handle)?;
                        }
                        return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, DS_OK)?;
                    }
                    Err(hr) => {
                        return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, hr)?;
                    }
                }
                Ok(())
            }),
        );
    }

    // Listener setters (3D spatialization state accepted and stored).
    for name in [
        "dsound::IDirectSound_SetPosition",
        "dsound::IDirectSound_SetVelocity",
        "dsound::IDirectSound_SetListenerPosition",
        "dsound::IDirectSound_SetListenerVelocity",
    ] {
        let st = Arc::clone(state);
        let is_pos = name.contains("Position");
        table.register_native_symbol(
            name,
            Arc::new(move |ctx, mem, _table| {
                let x = f32::from_bits(read_stack_arg(ctx, mem, 1)?);
                let y = f32::from_bits(read_stack_arg(ctx, mem, 2)?);
                let z = f32::from_bits(read_stack_arg(ctx, mem, 3)?);
                let mut guard = st.lock().unwrap();
                if is_pos {
                    guard.listener_position = [x, y, z];
                } else {
                    guard.listener_velocity = [x, y, z];
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 20 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    for name in [
        "dsound::IDirectSound_SetOrientation",
        "dsound::IDirectSound_SetListenerOrientation",
    ] {
        let st = Arc::clone(state);
        table.register_native_symbol(
            name,
            Arc::new(move |ctx, mem, _table| {
                let fx = f32::from_bits(read_stack_arg(ctx, mem, 1)?);
                let fy = f32::from_bits(read_stack_arg(ctx, mem, 2)?);
                let fz = f32::from_bits(read_stack_arg(ctx, mem, 3)?);
                let tx = f32::from_bits(read_stack_arg(ctx, mem, 4)?);
                let ty = f32::from_bits(read_stack_arg(ctx, mem, 5)?);
                let tz = f32::from_bits(read_stack_arg(ctx, mem, 6)?);
                let mut guard = st.lock().unwrap();
                guard.listener_front = [fx, fy, fz];
                guard.listener_top = [tx, ty, tz];
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 32 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    for name in [
        "dsound::IDirectSound_SetDistanceFactor",
        "dsound::IDirectSound_SetRolloffFactor",
        "dsound::IDirectSound_SetDopplerFactor",
    ] {
        let st = Arc::clone(state);
        table.register_native_symbol(
            name,
            Arc::new(move |ctx, mem, _table| {
                let val = f32::from_bits(read_stack_arg(ctx, mem, 1)?);
                let mut guard = st.lock().unwrap();
                if name.ends_with("DistanceFactor") {
                    guard.distance_factor = val;
                } else if name.ends_with("RolloffFactor") {
                    guard.rolloff_factor = val;
                } else {
                    guard.doppler_factor = val;
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSound_CommitDeferredSettings(LPDIRECTSOUND pDS)
    table.register_native_symbol(
        "dsound::IDirectSound_CommitDeferredSettings",
        Arc::new(|ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, DS_OK)?;
            Ok(())
        }),
    );

    // HRESULT IDirectSound_GetTime(LPDIRECTSOUND pDS, REFERENCE_TIME *prtCurrent)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSound_GetTime",
            Arc::new(move |ctx, mem, _table| {
                let out_va = read_stack_arg(ctx, mem, 1)?;
                let frames = st.lock().unwrap().sample_clock;
                // Convert 48 kHz frames to 100-nanosecond REFERENCE_TIME units.
                let ref_time = frames.saturating_mul(10_000_000) / u64::from(MIXER_SAMPLE_RATE);
                if out_va != 0 {
                    mem.write_u64(out_va, ref_time)?;
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }
}
