//! Xbox `IDirectSoundBuffer` HLE shims.

use std::sync::{Arc, Mutex};

use b3_runtime::{Abi, DispatchTable, read_stack_arg, return_with_abi};

use crate::{
    DS_OK, DSBPLAY_LOOPING, DSBSTATUS_LOOPING, DSBSTATUS_PLAYING, DSERR_INVALIDPARAM,
    DSoundHleState, decode_guest_audio_bytes,
};

fn load_buffer_region_into_voice(
    state: &mut DSoundHleState,
    mem: &b3_runtime::GuestMemory,
    buf_va: u32,
) {
    let Some(meta) = state.buffer_meta.get(&buf_va).cloned() else {
        return;
    };
    if meta.data_va == 0 || meta.data_size == 0 {
        return;
    }
    let start_off = meta.play_start.min(meta.data_size);
    let len = if meta.play_length == 0 {
        meta.data_size.saturating_sub(start_off)
    } else {
        meta.play_length.min(meta.data_size.saturating_sub(start_off))
    };
    if len == 0 {
        return;
    }
    let mut raw = vec![0u8; len as usize];
    if mem.read_bytes(meta.data_va.wrapping_add(start_off), &mut raw).is_ok() {
        let pcm = decode_guest_audio_bytes(&raw, meta.format_tag, meta.channels, meta.bits_per_sample);
        state
            .mixer
            .set_voice_pcm16(meta.voice_id, pcm, meta.channels.max(1));
    }
}

/// Registers all `IDirectSoundBuffer_*` entry points.
pub fn register(table: &mut DispatchTable, state: &Arc<Mutex<DSoundHleState>>) {
    // ULONG IDirectSoundBuffer_AddRef(pBuffer)
    table.register_native_symbol(
        "dsound::IDirectSoundBuffer_AddRef",
        Arc::new(|ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 1)?;
            Ok(())
        }),
    );

    // ULONG IDirectSoundBuffer_Release(pBuffer)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_Release",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let mut guard = st.lock().unwrap();
                if let Some(voice_id) = guard.buffers.remove(&buf_va) {
                    guard.mixer.free_voice(voice_id);
                }
                guard.buffer_meta.remove(&buf_va);
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_SetBufferData(pBuffer, pvBufferData, dwBufferBytes)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_SetBufferData",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let data_va = read_stack_arg(ctx, mem, 1)?;
                let data_size = read_stack_arg(ctx, mem, 2)?;
                let mut guard = st.lock().unwrap();
                if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                    meta.data_va = data_va;
                    meta.data_size = data_size;
                    meta.play_start = 0;
                    meta.play_length = data_size;
                    // Avoid decoding an entire multi-MB sound bank before SetFormat/SetPlayRegion.
                    if data_size <= 256 * 1024 {
                        load_buffer_region_into_voice(&mut guard, mem, buf_va);
                    }
                    static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    let n = CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if n < 8 {
                        if let Some(m) = guard.buffer_meta.get(&buf_va) {
                            eprintln!(
                                "TRACE dsound::SetBufferData(#{n}) buf={buf_va:#010X} data={:#010X} sz={} tag={:#x} ch={} sr={} bits={}",
                                m.data_va, m.data_size, m.format_tag, m.channels, m.sample_rate, m.bits_per_sample
                            );
                        }
                    }
                    return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, DS_OK)?;
                } else {
                    return_with_abi(
                        ctx,
                        mem,
                        Abi::Stdcall { stack_bytes: 12 },
                        DSERR_INVALIDPARAM,
                    )?;
                }
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_SetPlayRegion(pBuffer, dwPlayStart, dwPlayLength)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_SetPlayRegion",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let play_start = read_stack_arg(ctx, mem, 1)?;
                let play_length = read_stack_arg(ctx, mem, 2)?;
                let mut guard = st.lock().unwrap();
                if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                    meta.play_start = play_start;
                    meta.play_length = play_length;
                    load_buffer_region_into_voice(&mut guard, mem, buf_va);
                    static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    let n = CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if n < 8 {
                        if let Some(m) = guard.buffer_meta.get(&buf_va) {
                            eprintln!(
                                "TRACE dsound::SetBufferData(#{n}) buf={buf_va:#010X} data={:#010X} sz={} tag={:#x} ch={} sr={} bits={}",
                                m.data_va, m.data_size, m.format_tag, m.channels, m.sample_rate, m.bits_per_sample
                            );
                        }
                    }
                    return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, DS_OK)?;
                } else {
                    return_with_abi(
                        ctx,
                        mem,
                        Abi::Stdcall { stack_bytes: 12 },
                        DSERR_INVALIDPARAM,
                    )?;
                }
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_SetLoopRegion(pBuffer, dwLoopStart, dwLoopLength)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_SetLoopRegion",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let loop_start = read_stack_arg(ctx, mem, 1)?;
                let loop_length = read_stack_arg(ctx, mem, 2)?;
                let mut guard = st.lock().unwrap();
                if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                    meta.loop_start = loop_start;
                    meta.loop_length = loop_length;
                    return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, DS_OK)?;
                } else {
                    return_with_abi(
                        ctx,
                        mem,
                        Abi::Stdcall { stack_bytes: 12 },
                        DSERR_INVALIDPARAM,
                    )?;
                }
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_Lock(pBuffer, dwOffset, dwBytes, ppvAudioPtr1, pdwAudioBytes1, ppvAudioPtr2, pdwAudioBytes2, dwFlags)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_Lock",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let offset = read_stack_arg(ctx, mem, 1)?;
                let bytes = read_stack_arg(ctx, mem, 2)?;
                let ppv1 = read_stack_arg(ctx, mem, 3)?;
                let pdw1 = read_stack_arg(ctx, mem, 4)?;
                let ppv2 = read_stack_arg(ctx, mem, 5)?;
                let pdw2 = read_stack_arg(ctx, mem, 6)?;

                let mut guard = st.lock().unwrap();
                let Some(meta) = guard.buffer_meta.get_mut(&buf_va) else {
                    return_with_abi(
                        ctx,
                        mem,
                        Abi::Stdcall { stack_bytes: 32 },
                        DSERR_INVALIDPARAM,
                    )?;
                    return Ok(());
                };
                let lock_ptr = meta.data_va.wrapping_add(offset);
                let avail = meta.data_size.saturating_sub(offset);
                let lock_len = if bytes == 0 { avail } else { bytes.min(avail) };
                meta.locked_va = lock_ptr;
                meta.locked_size = lock_len;

                if ppv1 != 0 {
                    mem.write_u32(ppv1, lock_ptr)?;
                }
                if pdw1 != 0 {
                    mem.write_u32(pdw1, lock_len)?;
                }
                if ppv2 != 0 {
                    mem.write_u32(ppv2, 0)?;
                }
                if pdw2 != 0 {
                    mem.write_u32(pdw2, 0)?;
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 32 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_Unlock(pBuffer, pvLock1, dwLockSize1, pvLock2, dwLockSize2)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_Unlock",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let mut guard = st.lock().unwrap();
                if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                    meta.locked_va = 0;
                    meta.locked_size = 0;
                    load_buffer_region_into_voice(&mut guard, mem, buf_va);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 20 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_Play(pBuffer, dwReserved1, dwReserved2, dwFlags)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_Play",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let flags = read_stack_arg(ctx, mem, 3)?;
                let looping = (flags & DSBPLAY_LOOPING) != 0;
                let mut guard = st.lock().unwrap();
                if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                    let voice_id = meta.voice_id;
                    meta.looping = looping;
                    guard.mixer.play_voice(voice_id, looping);
                    static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    let n = CNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if n < 10 {
                        eprintln!("TRACE dsound::Play(#{n}) buf={buf_va:#010X} voice={voice_id} looping={looping}");
                    }
                    return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, DS_OK)?;
                } else {
                    return_with_abi(
                        ctx,
                        mem,
                        Abi::Stdcall { stack_bytes: 16 },
                        DSERR_INVALIDPARAM,
                    )?;
                }
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_PlayEx(pBuffer, rtTimeStamp, dwFlags)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_PlayEx",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let flags = read_stack_arg(ctx, mem, 3)?;
                let looping = (flags & DSBPLAY_LOOPING) != 0;
                let mut guard = st.lock().unwrap();
                if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                    let voice_id = meta.voice_id;
                    meta.looping = looping;
                    guard.mixer.play_voice(voice_id, looping);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_Stop(pBuffer)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_Stop",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let mut guard = st.lock().unwrap();
                if let Some(&voice_id) = guard.buffers.get(&buf_va) {
                    guard.mixer.stop_voice(voice_id);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_StopEx(pBuffer, rtTimeStamp, dwFlags)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_StopEx",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let mut guard = st.lock().unwrap();
                if let Some(&voice_id) = guard.buffers.get(&buf_va) {
                    guard.mixer.stop_voice(voice_id);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_GetStatus(pBuffer, pdwStatus)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_GetStatus",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let out_va = read_stack_arg(ctx, mem, 1)?;
                let status = {
                    let guard = st.lock().unwrap();
                    if let Some(meta) = guard.buffer_meta.get(&buf_va) {
                        if guard.mixer.voice_is_playing(meta.voice_id) {
                            if meta.looping {
                                DSBSTATUS_PLAYING | DSBSTATUS_LOOPING
                            } else {
                                DSBSTATUS_PLAYING
                            }
                        } else {
                            0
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

    // HRESULT IDirectSoundBuffer_GetCurrentPosition(pBuffer, pdwPlayCursor, pdwWriteCursor)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_GetCurrentPosition",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let play_va = read_stack_arg(ctx, mem, 1)?;
                let write_va = read_stack_arg(ctx, mem, 2)?;
                let pos_bytes = {
                    let guard = st.lock().unwrap();
                    if let Some(meta) = guard.buffer_meta.get(&buf_va) {
                        let frames = guard.mixer.voice_position(meta.voice_id);
                        let bytes_per_sample = (meta.bits_per_sample / 8).max(1) as usize;
                        (frames * meta.channels.max(1) * bytes_per_sample) as u32
                    } else {
                        0
                    }
                };
                if play_va != 0 {
                    mem.write_u32(play_va, pos_bytes)?;
                }
                if write_va != 0 {
                    mem.write_u32(write_va, pos_bytes)?;
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_SetCurrentPosition(pBuffer, dwNewPosition)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_SetCurrentPosition",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let new_pos = read_stack_arg(ctx, mem, 1)?;
                let mut guard = st.lock().unwrap();
                if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                    meta.play_start = new_pos.min(meta.data_size);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_SetFrequency(pBuffer, dwFrequency)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_SetFrequency",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let freq = read_stack_arg(ctx, mem, 1)?;
                let mut guard = st.lock().unwrap();
                if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                    let voice_id = meta.voice_id;
                    meta.sample_rate = freq;
                    guard.mixer.set_voice_frequency(voice_id, freq);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_SetVolume(pBuffer, lVolume)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_SetVolume",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let vol_mb = read_stack_arg(ctx, mem, 1)? as i32;
                let mut guard = st.lock().unwrap();
                if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                    let voice_id = meta.voice_id;
                    let headroom = meta.headroom_mb;
                    meta.volume_mb = vol_mb;
                    guard.mixer.set_voice_volume(voice_id, vol_mb, headroom);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_SetHeadroom(pBuffer, dwHeadroom)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_SetHeadroom",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let headroom_mb = read_stack_arg(ctx, mem, 1)? as i32;
                let mut guard = st.lock().unwrap();
                if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                    let voice_id = meta.voice_id;
                    let vol = meta.volume_mb;
                    meta.headroom_mb = headroom_mb;
                    guard.mixer.set_voice_volume(voice_id, vol, headroom_mb);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_SetMixBins(pBuffer, pMixBins)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_SetMixBins",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let _mixbins_va = read_stack_arg(ctx, mem, 1)?;
                let mut guard = st.lock().unwrap();
                if let Some(voice_id) = guard.buffer_meta.get(&buf_va).map(|meta| meta.voice_id) {
                    guard.mixer.set_voice_mixbins(voice_id, 1.0, 1.0);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }

    // HRESULT IDirectSoundBuffer_SetFormat(pBuffer, pWaveFormatEx)
    {
        let st = Arc::clone(state);
        table.register_native_symbol(
            "dsound::IDirectSoundBuffer_SetFormat",
            Arc::new(move |ctx, mem, _table| {
                let buf_va = read_stack_arg(ctx, mem, 0)?;
                let wfx_va = read_stack_arg(ctx, mem, 1)?;
                if wfx_va != 0
                    && let Ok(fmt) = crate::read_wave_format(mem, wfx_va)
                {
                    let mut guard = st.lock().unwrap();
                    if let Some(meta) = guard.buffer_meta.get_mut(&buf_va) {
                        meta.format_tag = fmt.format_tag;
                        meta.channels = fmt.channels.max(1) as usize;
                        meta.sample_rate = fmt.sample_rate.max(1);
                        meta.bits_per_sample = fmt.bits_per_sample;
                        let voice_id = meta.voice_id;
                        let sr = meta.sample_rate;
                        guard.mixer.set_voice_frequency(voice_id, sr);
                    }
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, DS_OK)?;
                Ok(())
            }),
        );
    }
}
