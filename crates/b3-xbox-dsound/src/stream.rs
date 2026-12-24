//! Xbox `IDirectSoundStream` HLE shims.

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

use crate::{
    DS_OK, DSERR_INVALIDPARAM, DSSTREAMSTATUS_PLAYING, DSSTREAMSTATUS_READY, DSoundHleState,
    PendingStreamPacket, XMEDIAPACKET_STATUS_COMPLETED, XMEDIAPACKET_STATUS_PENDING,
    decode_guest_audio_bytes,
};

/// Retires any completed stream packets on the calling guest thread so their
/// completion callbacks run safely with a valid `CpuContext` and without holding
/// the DirectSound mutex.
fn retire_completed_packets(
    st: &Arc<Mutex<DSoundHleState>>,
    ctx: &mut b3_runtime::CpuContext,
    mem: &b3_runtime::GuestMemory,
    dispatch: &DispatchTable,
) -> Result<(), b3_runtime::ExecTrap> {
    let completed = {
        let mut guard = st.lock().unwrap();
        let mut still_pending = Vec::with_capacity(guard.pending_packets.len());
        let mut retired = Vec::new();
        let pending = std::mem::take(&mut guard.pending_packets);
        for pkt in pending {
            let paused = guard
                .streams
                .get(&pkt.stream_va)
                .is_some_and(|info| info.paused);
            let consumed = guard.mixer.voice_frames_consumed(pkt.voice_id);
            if !paused && consumed >= pkt.end_frame {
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
        retired
    };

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
    Ok(())
}

/// Registers all `IDirectSoundStream_*` entry points.
pub fn register(table: &mut DispatchTable, state: &Arc<Mutex<DSoundHleState>>) {
    // ULONG IDirectSoundStream_AddRef(pStream)
    table.register_native_symbol(
        "dsound::IDirectSoundStream_AddRef",
        Arc::new(|ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 1)?;
            Ok(())
        }),
    );

    // ULONG IDirectSoundStream_Release(pStream)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundStream_Release",
            Arc::new(move |ctx, mem, _table| {
                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let mut guard = st.lock().unwrap();
                if let Some(info) = guard.streams.remove(&stream_va) {
                    guard.mixer.free_voice(info.voice_id);
                }
                guard
                    .pending_packets
                    .retain(|pkt| pkt.stream_va != stream_va);
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundStream_Process(pStream, pInputPacket, pOutputPacket)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundStream_Process",
            Arc::new(move |ctx, mem, dispatch| {
                // Retire any already-finished packets before appending new data.
                retire_completed_packets(&st, ctx, mem, dispatch)?;

                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let pkt_va = read_stack_arg(ctx, mem, 1)?;
                if pkt_va == 0 {
                    return_with_abi(
                        ctx,
                        mem,
                        Abi::Stdcall { stack_bytes: 12 },
                        DSERR_INVALIDPARAM,
                    )?;
                    return Ok(());
                }

                // Read XMEDIAPACKET layout (24 bytes):
                // +0x00 pvBuffer
                // +0x04 dwMaxSize
                // +0x08 pdwCompletedSize
                // +0x0C pdwStatus
                // +0x10 hCompletionEvent
                // +0x14 pContext
                let buffer_va = mem.read_u32(pkt_va)?;
                let max_size = mem.read_u32(pkt_va.wrapping_add(0x04))?;
                let completed_size_va = mem.read_u32(pkt_va.wrapping_add(0x08))?;
                let status_va = mem.read_u32(pkt_va.wrapping_add(0x0C))?;
                let _completion_event = mem.read_u32(pkt_va.wrapping_add(0x10))?;
                let context = mem.read_u32(pkt_va.wrapping_add(0x14))?;

                if status_va != 0 {
                    mem.write_u32(status_va, XMEDIAPACKET_STATUS_PENDING)?;
                }

                let raw = if buffer_va != 0 && max_size > 0 {
                    let mut buf = vec![0u8; max_size as usize];
                    mem.read_bytes(buffer_va, &mut buf)?;
                    buf
                } else {
                    Vec::new()
                };

                let mut guard = st.lock().unwrap();
                let Some(info) = guard.streams.get(&stream_va).cloned() else {
                    return_with_abi(
                        ctx,
                        mem,
                        Abi::Stdcall { stack_bytes: 12 },
                        DSERR_INVALIDPARAM,
                    )?;
                    return Ok(());
                };

                let ch = info.channels.max(1);
                let pcm = decode_guest_audio_bytes(
                    &raw,
                    info.format_tag,
                    ch,
                    info.bits_per_sample,
                );
                let pkt_frames = (pcm.len() / ch) as u64;
                let end_frame = {
                    let s = guard.streams.get_mut(&stream_va).unwrap();
                    s.total_submitted_frames = s.total_submitted_frames.saturating_add(pkt_frames);
                    s.total_submitted_frames
                };
                guard.mixer.append_voice_pcm16(info.voice_id, &pcm, ch);
                guard.mixer.set_voice_frequency(info.voice_id, info.sample_rate);
                guard
                    .mixer
                    .set_voice_volume(info.voice_id, info.volume_mb, info.headroom_mb);
                if !info.paused {
                    guard.mixer.play_voice(info.voice_id, false);
                }

                guard.pending_packets.push(PendingStreamPacket {
                    stream_va,
                    buffer_va,
                    max_size,
                    status_va,
                    completed_size_va,
                    callback_va: info.callback_va,
                    context,
                    voice_id: info.voice_id,
                    end_frame,
                });

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundStream_Flush(pStream)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundStream_Flush",
            Arc::new(move |ctx, mem, dispatch| {
                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let flushed = {
                    let mut guard = st.lock().unwrap();
                    if let Some(info) = guard.streams.get_mut(&stream_va) {
                        let voice_id = info.voice_id;
                        info.total_submitted_frames = 0;
                        guard.mixer.clear_voice_pcm(voice_id);
                    }
                    let mut keep = Vec::new();
                    let mut out = Vec::new();
                    let pending = std::mem::take(&mut guard.pending_packets);
                    for pkt in pending {
                        if pkt.stream_va == stream_va {
                            let stream_ctx = guard
                                .streams
                                .get(&stream_va)
                                .map_or(0, |info| info.context);
                            out.push((pkt, stream_ctx));
                        } else {
                            keep.push(pkt);
                        }
                    }
                    guard.pending_packets = keep;
                    out
                };

                for (pkt, stream_ctx) in flushed {
                    if pkt.completed_size_va != 0 {
                        mem.write_u32(pkt.completed_size_va, 0)?;
                    }
                    if pkt.status_va != 0 {
                        mem.write_u32(pkt.status_va, XMEDIAPACKET_STATUS_COMPLETED)?;
                    }
                    if pkt.callback_va != 0 {
                        dispatch.call_guest(
                            ctx,
                            mem,
                            Abi::Stdcall { stack_bytes: 12 },
                            pkt.callback_va,
                            &[stream_ctx, pkt.context, XMEDIAPACKET_STATUS_COMPLETED],
                        )?;
                    }
                }

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundStream_Discontinuity(pStream)
    table.register_native_symbol(
        "dsound::IDirectSoundStream_Discontinuity",
        Arc::new(|ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, DS_OK)?;
            Ok(())
        }),
    );

    // HRESULT IDirectSoundStream_GetInfo(pStream, pInfo)
    table.register_native_symbol(
        "dsound::IDirectSoundStream_GetInfo",
        Arc::new(|ctx, mem, _table| {
            let info_va = read_stack_arg(ctx, mem, 1)?;
            if info_va != 0 {
                // XMEDIAINFO: dwFlags, dwInputSize, dwOutputSize, dwMaxLookahead
                mem.write_u32(info_va, 0)?;
                mem.write_u32(info_va.wrapping_add(4), 0)?;
                mem.write_u32(info_va.wrapping_add(8), 0)?;
                mem.write_u32(info_va.wrapping_add(12), 0)?;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
            Ok(())
        }),
    );

    // HRESULT IDirectSoundStream_GetStatus(pStream, pdwStatus)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundStream_GetStatus",
            Arc::new(move |ctx, mem, dispatch| {
                // Retire finished packets on every poll so the game refills the ring smoothly.
                retire_completed_packets(&st, ctx, mem, dispatch)?;

                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let out_va = read_stack_arg(ctx, mem, 1)?;
                let status = {
                    let guard = st.lock().unwrap();
                    if let Some(info) = guard.streams.get(&stream_va) {
                        if guard.mixer.voice_is_playing(info.voice_id) {
                            DSSTREAMSTATUS_READY | DSSTREAMSTATUS_PLAYING
                        } else {
                            DSSTREAMSTATUS_READY
                        }
                    } else {
                        0
                    }
                };
                if out_va != 0 {
                    mem.write_u32(out_va, status)?;
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundStream_SetVolume(pStream, lVolume)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundStream_SetVolume",
            Arc::new(move |ctx, mem, _table| {
                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let vol_mb = read_stack_arg(ctx, mem, 1)? as i32;
                let mut guard = st.lock().unwrap();
                if let Some(info) = guard.streams.get_mut(&stream_va) {
                    let voice_id = info.voice_id;
                    let headroom = info.headroom_mb;
                    info.volume_mb = vol_mb;
                    guard.mixer.set_voice_volume(voice_id, vol_mb, headroom);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundStream_SetFrequency(pStream, dwFrequency)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundStream_SetFrequency",
            Arc::new(move |ctx, mem, _table| {
                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let freq = read_stack_arg(ctx, mem, 1)?;
                let mut guard = st.lock().unwrap();
                if let Some(info) = guard.streams.get_mut(&stream_va) {
                    let voice_id = info.voice_id;
                    info.sample_rate = freq;
                    guard.mixer.set_voice_frequency(voice_id, freq);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundStream_SetHeadroom(pStream, dwHeadroom)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundStream_SetHeadroom",
            Arc::new(move |ctx, mem, _table| {
                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let headroom_mb = read_stack_arg(ctx, mem, 1)? as i32;
                let mut guard = st.lock().unwrap();
                if let Some(info) = guard.streams.get_mut(&stream_va) {
                    let voice_id = info.voice_id;
                    let vol = info.volume_mb;
                    info.headroom_mb = headroom_mb;
                    guard.mixer.set_voice_volume(voice_id, vol, headroom_mb);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundStream_SetMixBins(pStream, pMixBins)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundStream_SetMixBins",
            Arc::new(move |ctx, mem, _table| {
                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let _mixbins_va = read_stack_arg(ctx, mem, 1)?;
                let mut guard = st.lock().unwrap();
                if let Some(voice_id) = guard.streams.get(&stream_va).map(|info| info.voice_id) {
                    guard.mixer.set_voice_mixbins(voice_id, 1.0, 1.0);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundStream_SetFormat(pStream, pWaveFormatEx)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundStream_SetFormat",
            Arc::new(move |ctx, mem, _table| {
                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let wfx_va = read_stack_arg(ctx, mem, 1)?;
                if wfx_va != 0
                    && let Ok(fmt) = crate::read_wave_format(mem, wfx_va)
                {
                    let mut guard = st.lock().unwrap();
                    if let Some(info) = guard.streams.get_mut(&stream_va) {
                        info.format_tag = fmt.format_tag;
                        info.channels = fmt.channels.max(1) as usize;
                        info.sample_rate = fmt.sample_rate.max(1);
                        info.bits_per_sample = fmt.bits_per_sample;
                        let voice_id = info.voice_id;
                        let sr = info.sample_rate;
                        guard.mixer.set_voice_frequency(voice_id, sr);
                    }
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundStream_Pause(pStream, dwPause)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundStream_Pause",
            Arc::new(move |ctx, mem, _table| {
                let stream_va = read_stack_arg(ctx, mem, 0)?;
                let pause = read_stack_arg(ctx, mem, 1)? != 0;
                let mut guard = st.lock().unwrap();
                if let Some(info) = guard.streams.get_mut(&stream_va) {
                    info.paused = pause;
                    let voice_id = info.voice_id;
                    if pause {
                        guard.mixer.stop_voice(voice_id);
                    } else {
                        guard.mixer.play_voice(voice_id, false);
                    }
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // Populate IDirectSoundStream COM vtable thunks (offsets 0x00..=0x18).
    let vtbl = [
        table.alloc_synthetic_thunk("dsound::IDirectSoundStream_AddRef"),
        table.alloc_synthetic_thunk("dsound::IDirectSoundStream_Release"),
        table.alloc_synthetic_thunk("dsound::IDirectSoundStream_GetInfo"),
        table.alloc_synthetic_thunk("dsound::IDirectSoundStream_GetStatus"),
        table.alloc_synthetic_thunk("dsound::IDirectSoundStream_Process"),
        table.alloc_synthetic_thunk("dsound::IDirectSoundStream_Discontinuity"),
        table.alloc_synthetic_thunk("dsound::IDirectSoundStream_Flush"),
    ];
    if let Ok(mut guard) = state.lock() {
        guard.stream_vtbl_entries = vtbl;
    }
}
