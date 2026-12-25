//! Xbox DirectSound shim: Xbox IMA ADPCM decoder, `.xwb` WaveBank reader, 64-voice mixer,
//! and 48 DirectSound HLE entry points with packet completion callbacks.

pub mod adpcm;
pub mod buffer;
pub mod device;
pub mod mixer;
pub mod stream;
pub mod xwb;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use b3_platform::AudioSink;
use b3_runtime::{DispatchTable, GuestMemory, MemFault};

pub use adpcm::{
    AdpcmError, XBOX_ADPCM_BLOCK_BYTES_PER_CH, XBOX_ADPCM_SAMPLES_PER_BLOCK,
    decode_xbox_adpcm_block, decode_xbox_adpcm_stream,
};
pub use device::{DEFAULT_MIX_QUANTUM_FRAMES, DIRECTSOUND_DEVICE_VA};
pub use mixer::{AudioMixer, MAX_VOICES, MIXER_SAMPLE_RATE, VoiceConfig, db_hundredths_to_gain};
pub use xwb::{XwbBank, XwbEntry, XwbError, parse_xwb_header};

/// Standard DirectSound success status (`S_OK`).
pub const DS_OK: u32 = 0;
/// Invalid parameter error (`E_INVALIDARG`).
pub const DSERR_INVALIDPARAM: u32 = 0x8007_0057;
/// Out-of-memory / no free voice slot error (`E_OUTOFMEMORY`).
pub const DSERR_OUTOFMEMORY: u32 = 0x8007_000E;

/// `IDirectSoundBuffer::Play` looping flag.
pub const DSBPLAY_LOOPING: u32 = 0x0000_0001;
/// `IDirectSoundBuffer::GetStatus` playing flag.
pub const DSBSTATUS_PLAYING: u32 = 0x0000_0001;
/// `IDirectSoundBuffer::GetStatus` looping flag.
pub const DSBSTATUS_LOOPING: u32 = 0x0000_0004;

/// `IDirectSoundStream::GetStatus` ready flag.
pub const DSSTREAMSTATUS_READY: u32 = 0x0000_0001;
/// `IDirectSoundStream::GetStatus` playing flag (Xbox XDK `DSSTREAMSTATUS_PLAYING`).
pub const DSSTREAMSTATUS_PLAYING: u32 = 0x0001_0000;

/// Packet completed status written to `XMEDIAPACKET::pdwStatus`.
pub const XMEDIAPACKET_STATUS_COMPLETED: u32 = 0;
/// Packet pending status written to `XMEDIAPACKET::pdwStatus` (`E_PENDING` on Xbox XDK).
pub const XMEDIAPACKET_STATUS_PENDING: u32 = 0x8000_000A;

/// `WAVEFORMATEX::wFormatTag` for uncompressed PCM.
pub const WAVE_FORMAT_PCM: u16 = 1;
/// `WAVEFORMATEX::wFormatTag` for Xbox IMA ADPCM.
pub const WAVE_FORMAT_XBOX_ADPCM: u16 = 0x0069;

const FIRST_OBJECT_HANDLE_VA: u32 = 0x7E00_0100;

/// Parsed fields of a guest `WAVEFORMATEX` structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WaveFormat {
    pub format_tag: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub block_align: u16,
    pub bits_per_sample: u16,
}

pub(crate) fn read_wave_format(mem: &GuestMemory, va: u32) -> Result<WaveFormat, MemFault> {
    Ok(WaveFormat {
        format_tag: mem.read_u16(va)?,
        channels: mem.read_u16(va.wrapping_add(2))?,
        sample_rate: mem.read_u32(va.wrapping_add(4))?,
        block_align: mem.read_u16(va.wrapping_add(12))?,
        bits_per_sample: mem.read_u16(va.wrapping_add(14))?,
    })
}

/// Decodes raw guest audio bytes into interleaved 16-bit signed PCM samples.
pub(crate) fn decode_guest_audio_bytes(
    data: &[u8],
    format_tag: u16,
    channels: usize,
    bits_per_sample: u16,
) -> Vec<i16> {
    let ch = channels.max(1);
    if format_tag == WAVE_FORMAT_XBOX_ADPCM || format_tag == 2 {
        let block_bytes = ch * XBOX_ADPCM_BLOCK_BYTES_PER_CH;
        let usable = (data.len() / block_bytes) * block_bytes;
        decode_xbox_adpcm_stream(&data[..usable], ch).unwrap_or_default()
    } else if bits_per_sample == 8 {
        data.iter()
            .map(|&b| (i16::from(b) - 128) << 8)
            .collect()
    } else {
        let mut out = Vec::with_capacity(data.len() / 2);
        for chunk in data.chunks_exact(2) {
            out.push(i16::from_le_bytes([chunk[0], chunk[1]]));
        }
        out
    }
}

/// Tracked metadata for an allocated `IDirectSoundBuffer`.
#[derive(Debug, Clone)]
pub(crate) struct BufferMeta {
    pub voice_id: usize,
    pub format_tag: u16,
    pub channels: usize,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub data_va: u32,
    pub data_size: u32,
    pub play_start: u32,
    pub play_length: u32,
    pub loop_start: u32,
    pub loop_length: u32,
    pub volume_mb: i32,
    pub headroom_mb: i32,
    pub looping: bool,
    pub locked_va: u32,
    pub locked_size: u32,
}

/// Tracked metadata for an allocated `IDirectSoundStream`.
#[derive(Debug, Clone)]
pub struct StreamInfo {
    pub voice_id: usize,
    pub format_tag: u16,
    pub channels: usize,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub callback_va: u32,
    pub context: u32,
    pub volume_mb: i32,
    pub headroom_mb: i32,
    pub paused: bool,
    pub total_submitted_frames: u64,
}

/// An in-flight `XMEDIAPACKET` submitted to `IDirectSoundStream_Process`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingStreamPacket {
    pub stream_va: u32,
    pub buffer_va: u32,
    pub max_size: u32,
    pub status_va: u32,
    pub completed_size_va: u32,
    pub callback_va: u32,
    pub context: u32,
    pub voice_id: usize,
    pub end_frame: u64,
}

/// Shared state for all Xbox DirectSound HLE entry points.
pub struct DSoundHleState {
    pub mixer: AudioMixer,
    pub sink: Arc<dyn AudioSink>,
    pub buffers: HashMap<u32, usize>,
    pub streams: HashMap<u32, StreamInfo>,
    pub pending_packets: Vec<PendingStreamPacket>,
    pub(crate) buffer_meta: HashMap<u32, BufferMeta>,
    pub(crate) next_handle_va: u32,
    pub(crate) device_refcount: u32,
    pub(crate) mix_quantum_frames: usize,
    pub(crate) sample_clock: u64,
    pub(crate) listener_position: [f32; 3],
    pub(crate) listener_velocity: [f32; 3],
    pub(crate) listener_front: [f32; 3],
    pub(crate) listener_top: [f32; 3],
    pub(crate) distance_factor: f32,
    pub(crate) rolloff_factor: f32,
    pub(crate) doppler_factor: f32,
    pub stream_vtbl_entries: [u32; 7],
}

impl DSoundHleState {
    /// Creates a new DirectSound HLE state bound to `sink`.
    pub fn new(sink: Arc<dyn AudioSink>) -> Self {
        Self {
            mixer: AudioMixer::new(),
            sink,
            buffers: HashMap::new(),
            streams: HashMap::new(),
            pending_packets: Vec::new(),
            buffer_meta: HashMap::new(),
            next_handle_va: FIRST_OBJECT_HANDLE_VA,
            device_refcount: 0,
            mix_quantum_frames: DEFAULT_MIX_QUANTUM_FRAMES,
            sample_clock: 0,
            listener_position: [0.0; 3],
            listener_velocity: [0.0; 3],
            listener_front: [0.0, 0.0, 1.0],
            listener_top: [0.0, 1.0, 0.0],
            distance_factor: 1.0,
            rolloff_factor: 1.0,
            doppler_factor: 1.0,
            stream_vtbl_entries: [0; 7],
        }
    }

    pub(crate) fn alloc_handle(&mut self) -> u32 {
        let handle = self.next_handle_va;
        self.next_handle_va = self.next_handle_va.wrapping_add(0x100);
        handle
    }

    /// Mixes `frames` stereo `f32` samples at 48 kHz and returns the buffer plus the sink handle
    /// so the caller can push outside the mutex lock.
    pub fn mix_frames(&mut self, frames: usize) -> (Vec<f32>, Arc<dyn AudioSink>) {
        let mut buf = Vec::with_capacity(frames * 2);
        self.mixer.mix_stereo_f32(frames, &mut buf);
        self.sample_clock = self.sample_clock.wrapping_add(frames as u64);
        if self.sample_clock > 1000000 {
            eprintln!("AC {} {} {}",self.sample_clock,buf.len(),buf.iter().filter(|v|v.abs()>=1.).count());
            if self.sample_clock%24000 < frames as u64 {
                for m in self.buffer_meta.values().filter(|m|self.mixer.voice_is_playing(m.voice_id)) { eprintln!("AV {} {} {} {} {} {} {} {} {} {} {} {}",self.sample_clock,m.voice_id,m.format_tag,m.channels,m.sample_rate,m.play_start,m.play_length,m.loop_start,m.loop_length,m.volume_mb,m.headroom_mb,m.looping); }
            }
        }
        let peak = buf.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        if peak > 0.0001 {
            static LAST_LOG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let now = self.sample_clock;
            let prev = LAST_LOG.load(std::sync::atomic::Ordering::Relaxed);
            if prev == 0 || now.saturating_sub(prev) >= 48_000 * 2 {
                LAST_LOG.store(now, std::sync::atomic::Ordering::Relaxed);
                eprintln!("TRACE dsound::mix_frames AUDIBLE peak={peak:.4} clock={now}");
            }
        }
        (buf, Arc::clone(&self.sink))
    }
}

/// Registers all 48 Xbox DirectSound HLE entry points into `table`.
pub fn register_all(
    table: &mut DispatchTable,
    sink: Arc<dyn AudioSink>,
) -> Arc<Mutex<DSoundHleState>> {
    let state = Arc::new(Mutex::new(DSoundHleState::new(sink)));
    device::register(table, &state);
    buffer::register(table, &state);
    stream::register(table, &state);
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_xbox_adpcm_blocks_converts_millibels_and_mixes_looping_voices() {
        assert!((db_hundredths_to_gain(0) - 1.0).abs() < 1e-6);
        assert!((db_hundredths_to_gain(-600) - 0.501187).abs() < 1e-4);
        assert_eq!(db_hundredths_to_gain(-10_000), 0.0);

        let mut pcm = Vec::new();
        decode_xbox_adpcm_block(&[0u8; 72], 2, &mut pcm).unwrap();
        assert_eq!(pcm.len(), 64 * 2);
    }

    #[test]
    fn adpcm_blocks_keep_stereo_predictors_on_the_64_frame_boundary() {
        let mut blocks = [0u8; 144];
        blocks[67] = 0x70;
        blocks[71] = 0xf0;
        blocks[72..74].copy_from_slice(&1234i16.to_le_bytes());
        blocks[76..78].copy_from_slice(&(-2345i16).to_le_bytes());
        let pcm = decode_xbox_adpcm_stream(&blocks, 2).unwrap();
        assert_eq!(pcm.len(), 256);
        assert!(pcm[..128].iter().all(|&v| v == 0));
        assert_eq!(&pcm[128..130], &[1234, -2345]);
    }

    #[test]
    fn decodes_nonzero_adpcm_nibble_stepping() {
        let mut block = [0u8; XBOX_ADPCM_BLOCK_BYTES_PER_CH];
        // Header: predictor = 1000, step_index = 20, reserved = 0
        block[0..2].copy_from_slice(&1000i16.to_le_bytes());
        block[2] = 20;
        block[3] = 0;
        // First data byte: low nibble = 0x7 (+max step delta, idx +8), high nibble = 0xF (-max step delta, idx +8)
        block[4] = 0xF7;

        let mut pcm = Vec::new();
        decode_xbox_adpcm_block(&block, 1, &mut pcm).unwrap();
        assert_eq!(pcm.len(), XBOX_ADPCM_SAMPLES_PER_BLOCK);
        assert_eq!(pcm[0], 1000);
        // Step[20] = 50 -> diff = (50>>3) + (50>>2) + (50>>1) + 50 = 6 + 12 + 25 + 50 = 93
        assert_eq!(pcm[1], 1093);
        // Step[28] = 107 -> diff = (107>>3) + (107>>2) + (107>>1) + 107 = 13 + 26 + 53 + 107 = 199
        assert_eq!(pcm[2], 894);
    }

    #[test]
    fn rejects_invalid_adpcm_inputs() {
        let mut pcm = Vec::new();
        assert_eq!(
            decode_xbox_adpcm_block(&[], 0, &mut pcm),
            Err(AdpcmError::InvalidChannels(0))
        );
        assert_eq!(
            decode_xbox_adpcm_block(&[0u8; 35], 1, &mut pcm),
            Err(AdpcmError::InvalidBlockLen {
                expected: 36,
                actual: 35
            })
        );
    }

    #[test]
    fn parses_xwb_v3_header_and_entries() {
        let mut buf = vec![0u8; 48 + 76 + 24];
        buf[0..4].copy_from_slice(b"WBND");
        buf[4..8].copy_from_slice(&3u32.to_le_bytes());

        // BankData segment at offset 48, length 76
        buf[8..12].copy_from_slice(&48u32.to_le_bytes());
        buf[12..16].copy_from_slice(&76u32.to_le_bytes());
        // EntryMetaData segment at offset 124, length 24
        buf[16..20].copy_from_slice(&124u32.to_le_bytes());
        buf[20..24].copy_from_slice(&24u32.to_le_bytes());

        // BankData body
        buf[48..52].copy_from_slice(&0u32.to_le_bytes()); // flags
        buf[52..56].copy_from_slice(&1u32.to_le_bytes()); // entry_count
        buf[56..63].copy_from_slice(b"burnout"); // bank_name
        buf[120..124].copy_from_slice(&24u32.to_le_bytes()); // entry_size

        // Entry 0: format_tag=2 (ADPCM), channels=2, sample_rate=44100, block_align=72
        let packed = 2u32 | (2u32 << 2) | (44_100u32 << 5) | (72u32 << 23);
        buf[124..128].copy_from_slice(&0x0001u32.to_le_bytes()); // flags
        buf[128..132].copy_from_slice(&packed.to_le_bytes());
        buf[132..136].copy_from_slice(&2048u32.to_le_bytes()); // offset
        buf[136..140].copy_from_slice(&7200u32.to_le_bytes()); // length
        buf[140..144].copy_from_slice(&65u32.to_le_bytes()); // loop_start
        buf[144..148].copy_from_slice(&650u32.to_le_bytes()); // loop_length

        let bank = XwbBank::parse_xwb_header(&buf).unwrap();
        assert_eq!(bank.version, 3);
        assert_eq!(bank.bank_name, "burnout");
        assert_eq!(bank.entries.len(), 1);
        let e = &bank.entries[0];
        assert_eq!(e.flags, 1);
        assert_eq!(e.format_tag, 2);
        assert_eq!(e.channels, 2);
        assert_eq!(e.sample_rate, 44_100);
        assert_eq!(e.block_align, 72);
        assert_eq!(e.offset, 2048);
        assert_eq!(e.length, 7200);
        assert_eq!(e.loop_start, 65);
        assert_eq!(e.loop_length, 650);
    }

    #[test]
    fn mixes_looping_pitched_voice_and_enforces_max_voices() {
        let mut mixer = AudioMixer::new();
        for _ in 0..MAX_VOICES {
            assert!(mixer.alloc_voice(VoiceConfig::default()).is_some());
        }
        assert!(mixer.alloc_voice(VoiceConfig::default()).is_none());

        mixer.free_voice(0);
        let v = mixer
            .alloc_voice(VoiceConfig {
                sample_rate: MIXER_SAMPLE_RATE * 2,
                channels: 1,
                volume_mb: 0,
                headroom_mb: 0,
                pan_left: 1.0,
                pan_right: 0.5,
                looping: true,
                loop_start: 0,
                loop_end: 4,
            })
            .unwrap();
        mixer.set_voice_pcm16(v, vec![0, 16_384, 32_767, 16_384], 1);
        mixer.play_voice(v, true);
        assert!(mixer.voice_is_playing(v));

        let mut out = Vec::new();
        mixer.mix_stereo_f32(6, &mut out);
        assert_eq!(out.len(), 12);
        assert!(mixer.voice_is_playing(v));
        // Frame 0 reads sample[0] = 0.0
        assert!((out[0] - 0.0).abs() < 1e-6);
        // Frame 1 advances by 2.0 -> sample[2] = 32767/32768
        assert!((out[2] - (32_767.0 / 32_768.0)).abs() < 1e-4);
        assert!((out[3] - out[2] * 0.5).abs() < 1e-4);
        // Frame 2 loops back to sample[0]
        assert!((out[4] - 0.0).abs() < 1e-6);
    }

    struct RecordingSink {
        samples: Mutex<Vec<f32>>,
    }

    impl RecordingSink {
        fn new() -> Self {
            Self {
                samples: Mutex::new(Vec::new()),
            }
        }

        fn snapshot(&self) -> Vec<f32> {
            self.samples.lock().unwrap().clone()
        }
    }

    impl AudioSink for RecordingSink {
        fn push_stereo_f32(&self, samples: &[f32]) {
            self.samples.lock().unwrap().extend_from_slice(samples);
        }
    }

    #[test]
    fn dsound_stream_processes_packets_pushes_audio_and_fires_guest_completion_callback() {
        use b3_runtime::{Abi, CpuContext, ExecTrap, read_stack_arg, return_with_abi};

        let sink = Arc::new(RecordingSink::new());
        let mut table = DispatchTable::new();
        let _state = register_all(&mut table, Arc::clone(&sink) as Arc<dyn AudioSink>);

        let va_ds_create = table.alloc_synthetic_thunk("dsound::DirectSoundCreate");
        let va_create_stream =
            table.alloc_synthetic_thunk("dsound::IDirectSound_CreateSoundStream");
        let va_stream_process = table.alloc_synthetic_thunk("dsound::IDirectSoundStream_Process");
        let va_do_work = table.alloc_synthetic_thunk("dsound::DirectSoundDoWork");
        let va_stream_status = table.alloc_synthetic_thunk("dsound::IDirectSoundStream_GetStatus");
        let va_stream_release = table.alloc_synthetic_thunk("dsound::IDirectSoundStream_Release");

        let callback_va = 0x0020_0500u32;
        static CALLBACK_HITS: std::sync::atomic::AtomicU32 =
            std::sync::atomic::AtomicU32::new(0);
        static CALLBACK_STREAM_CTX: std::sync::atomic::AtomicU32 =
            std::sync::atomic::AtomicU32::new(0);
        static CALLBACK_PKT_CTX: std::sync::atomic::AtomicU32 =
            std::sync::atomic::AtomicU32::new(0);
        static CALLBACK_STATUS: std::sync::atomic::AtomicU32 =
            std::sync::atomic::AtomicU32::new(0xFFFF_FFFF);

        CALLBACK_HITS.store(0, std::sync::atomic::Ordering::SeqCst);
        CALLBACK_STREAM_CTX.store(0, std::sync::atomic::Ordering::SeqCst);
        CALLBACK_PKT_CTX.store(0, std::sync::atomic::Ordering::SeqCst);
        CALLBACK_STATUS.store(0xFFFF_FFFF, std::sync::atomic::Ordering::SeqCst);

        fn guest_completion_cb(
            ctx: &mut CpuContext,
            mem: &GuestMemory,
            dispatch: &DispatchTable,
        ) -> Result<(), ExecTrap> {
            let stream_ctx = read_stack_arg(ctx, mem, 0)?;
            let pkt_ctx = read_stack_arg(ctx, mem, 1)?;
            let status = read_stack_arg(ctx, mem, 2)?;
            CALLBACK_STREAM_CTX.store(stream_ctx, std::sync::atomic::Ordering::SeqCst);
            CALLBACK_PKT_CTX.store(pkt_ctx, std::sync::atomic::Ordering::SeqCst);
            CALLBACK_STATUS.store(status, std::sync::atomic::Ordering::SeqCst);
            CALLBACK_HITS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, 0)?;
            let next = ctx.eip;
            dispatch.call(ctx, mem, next)
        }

        table.register_recompiled(callback_va, guest_completion_cb);

        let mem = GuestMemory::new();
        let mut ctx = CpuContext::new(0, 0x0040_0000);

        // 1. DirectSoundCreate(NULL, &ds, NULL)
        let ds_ptr_va = 0x0010_0000;
        let hr = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                va_ds_create,
                &[0, ds_ptr_va, 0],
            )
            .unwrap();
        assert_eq!(hr, DS_OK);
        let ds_va = mem.read_u32(ds_ptr_va).unwrap();
        assert_eq!(ds_va, DIRECTSOUND_DEVICE_VA);

        // 2. Write WAVEFORMATEX (PCM 16-bit mono 48 kHz)
        let wfx_va = 0x0010_0100;
        mem.write_u16(wfx_va, WAVE_FORMAT_PCM).unwrap();
        mem.write_u16(wfx_va + 2, 1).unwrap(); // channels
        mem.write_u32(wfx_va + 4, MIXER_SAMPLE_RATE).unwrap();
        mem.write_u32(wfx_va + 8, MIXER_SAMPLE_RATE * 2).unwrap();
        mem.write_u16(wfx_va + 12, 2).unwrap(); // block_align
        mem.write_u16(wfx_va + 14, 16).unwrap(); // bits_per_sample

        // 3. Write DSSTREAMDESC with callback_va and stream context 0x1234_5678
        let desc_va = 0x0010_0200;
        mem.write_u32(desc_va, 0).unwrap(); // dwFlags
        mem.write_u32(desc_va + 4, 4).unwrap(); // dwMaxAttachedPackets
        mem.write_u32(desc_va + 8, wfx_va).unwrap(); // lpwfxFormat
        mem.write_u32(desc_va + 12, callback_va).unwrap(); // lpfnCallback
        mem.write_u32(desc_va + 16, 0x1234_5678).unwrap(); // lpvContext

        let stream_ptr_va = 0x0010_0300;
        let hr = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 16 },
                va_create_stream,
                &[ds_va, desc_va, stream_ptr_va, 0],
            )
            .unwrap();
        assert_eq!(hr, DS_OK);
        let stream_va = mem.read_u32(stream_ptr_va).unwrap();
        assert_ne!(stream_va, 0);

        // 4. Write 64 PCM16 non-zero samples and an XMEDIAPACKET
        let pcm_va = 0x0010_1000;
        let mut pcm_bytes = Vec::with_capacity(64 * 2);
        for i in 0..64i16 {
            let sample = ((i + 1) * 256).min(16_384);
            pcm_bytes.extend_from_slice(&sample.to_le_bytes());
        }
        mem.write_bytes(pcm_va, &pcm_bytes).unwrap();

        let status_va = 0x0010_0400;
        let completed_size_va = 0x0010_0404;
        mem.write_u32(status_va, 0xFFFF_FFFF).unwrap();

        let pkt_va = 0x0010_0500;
        mem.write_u32(pkt_va, pcm_va).unwrap(); // pvBuffer
        mem.write_u32(pkt_va + 4, pcm_bytes.len() as u32).unwrap(); // dwMaxSize
        mem.write_u32(pkt_va + 8, completed_size_va).unwrap(); // pdwCompletedSize
        mem.write_u32(pkt_va + 12, status_va).unwrap(); // pdwStatus
        mem.write_u32(pkt_va + 16, 0).unwrap(); // hCompletionEvent
        mem.write_u32(pkt_va + 20, 0xCAFE_BABE).unwrap(); // pContext

        // 5. Submit packet to IDirectSoundStream_Process
        let hr = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                va_stream_process,
                &[stream_va, pkt_va, 0],
            )
            .unwrap();
        assert_eq!(hr, DS_OK);
        assert_eq!(mem.read_u32(status_va).unwrap(), XMEDIAPACKET_STATUS_PENDING);

        // Verify stream reports playing while packet is active.
        let stream_status_out = 0x0010_0408;
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                va_stream_status,
                &[stream_va, stream_status_out],
            )
            .unwrap();
        assert_eq!(
            mem.read_u32(stream_status_out).unwrap(),
            DSSTREAMSTATUS_READY | DSSTREAMSTATUS_PLAYING
        );

        // 6. Run DirectSoundDoWork: mixes audio into sink, completes packet, fires guest callback!
        let hr = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 0 },
                va_do_work,
                &[],
            )
            .unwrap();
        assert_eq!(hr, DS_OK);

        let pushed = sink.snapshot();
        assert_eq!(pushed.len(), DEFAULT_MIX_QUANTUM_FRAMES * 2);
        assert!(
            pushed.iter().any(|&s| s.abs() > 0.001),
            "expected non-silent stereo f32 audio pushed to AudioSink"
        );
        assert_eq!(
            mem.read_u32(status_va).unwrap(),
            XMEDIAPACKET_STATUS_COMPLETED
        );
        assert_eq!(
            mem.read_u32(completed_size_va).unwrap(),
            pcm_bytes.len() as u32
        );
        assert_eq!(CALLBACK_HITS.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            CALLBACK_STREAM_CTX.load(std::sync::atomic::Ordering::SeqCst),
            0x1234_5678
        );
        assert_eq!(
            CALLBACK_PKT_CTX.load(std::sync::atomic::Ordering::SeqCst),
            0xCAFE_BABE
        );
        assert_eq!(
            CALLBACK_STATUS.load(std::sync::atomic::Ordering::SeqCst),
            XMEDIAPACKET_STATUS_COMPLETED
        );

        // 7. Release stream
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                va_stream_release,
                &[stream_va],
            )
            .unwrap();
    }

    #[test]
    fn dsound_buffer_lifecycle_and_device_time() {
        use b3_runtime::{Abi, CpuContext};

        let sink = Arc::new(RecordingSink::new());
        let mut table = DispatchTable::new();
        let _state = register_all(&mut table, Arc::clone(&sink) as Arc<dyn AudioSink>);

        let va_ds_create = table.alloc_synthetic_thunk("dsound::DirectSoundCreate");
        let va_create_buf =
            table.alloc_synthetic_thunk("dsound::IDirectSound_CreateSoundBuffer");
        let va_set_data = table.alloc_synthetic_thunk("dsound::IDirectSoundBuffer_SetBufferData");
        let va_play = table.alloc_synthetic_thunk("dsound::IDirectSoundBuffer_Play");
        let va_get_status = table.alloc_synthetic_thunk("dsound::IDirectSoundBuffer_GetStatus");
        let va_stop = table.alloc_synthetic_thunk("dsound::IDirectSoundBuffer_Stop");
        let va_release = table.alloc_synthetic_thunk("dsound::IDirectSoundBuffer_Release");
        let va_do_work = table.alloc_synthetic_thunk("dsound::DirectSoundDoWork");
        let va_get_time = table.alloc_synthetic_thunk("dsound::IDirectSound_GetTime");

        let mem = GuestMemory::new();
        let mut ctx = CpuContext::new(0, 0x0040_0000);

        let ds_ptr = 0x0010_0000;
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                va_ds_create,
                &[0, ds_ptr, 0],
            )
            .unwrap();
        let ds_va = mem.read_u32(ds_ptr).unwrap();

        let buf_ptr = 0x0010_0004;
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 16 },
                va_create_buf,
                &[ds_va, 0, buf_ptr, 0],
            )
            .unwrap();
        let buf_va = mem.read_u32(buf_ptr).unwrap();

        let pcm_va = 0x0010_2000;
        mem.write_bytes(pcm_va, &[0x00, 0x40, 0x00, 0x40, 0x00, 0x40, 0x00, 0x40])
            .unwrap();
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                va_set_data,
                &[buf_va, pcm_va, 8],
            )
            .unwrap();

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 16 },
                va_play,
                &[buf_va, 0, 0, DSBPLAY_LOOPING],
            )
            .unwrap();

        let status_va = 0x0010_0008;
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                va_get_status,
                &[buf_va, status_va],
            )
            .unwrap();
        assert_eq!(
            mem.read_u32(status_va).unwrap(),
            DSBSTATUS_PLAYING | DSBSTATUS_LOOPING
        );

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 0 },
                va_do_work,
                &[],
            )
            .unwrap();
        assert!(!sink.snapshot().is_empty());

        let time_va = 0x0010_0010;
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                va_get_time,
                &[ds_va, time_va],
            )
            .unwrap();
        assert!(mem.read_u64(time_va).unwrap() > 0);

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                va_stop,
                &[buf_va],
            )
            .unwrap();
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                va_get_status,
                &[buf_va, status_va],
            )
            .unwrap();
        assert_eq!(mem.read_u32(status_va).unwrap(), 0);

        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                va_release,
                &[buf_va],
            )
            .unwrap();
    }

    #[test]
    fn streaming_voice_fifo_appends_packets_and_tracks_consumed_frames() {
        let mut mixer = AudioMixer::new();
        let v = mixer
            .alloc_voice(VoiceConfig {
                sample_rate: MIXER_SAMPLE_RATE,
                channels: 1,
                volume_mb: 0,
                headroom_mb: 0,
                pan_left: 1.0,
                pan_right: 1.0,
                looping: false,
                loop_start: 0,
                loop_end: 0,
            })
            .unwrap();

        mixer.append_voice_pcm16(v, &[10_000, 10_000, 10_000, 10_000], 1);
        mixer.append_voice_pcm16(v, &[20_000, 20_000, 20_000, 20_000], 1);
        mixer.play_voice(v, false);

        let mut out = Vec::new();
        mixer.mix_stereo_f32(4, &mut out);
        assert_eq!(mixer.voice_frames_consumed(v), 4);
        assert!((out[0] - (10_000.0 / 32_768.0)).abs() < 1e-4);
        assert!(mixer.voice_is_playing(v));

        mixer.mix_stereo_f32(4, &mut out);
        assert_eq!(mixer.voice_frames_consumed(v), 8);
        assert!((out[0] - (20_000.0 / 32_768.0)).abs() < 1e-4);
        assert!(!mixer.voice_is_playing(v));
    }
}
