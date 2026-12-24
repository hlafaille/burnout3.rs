//! Pure-Rust SDL3 audio sink backed by `SDL_AudioStream`.

use std::sync::{Arc, Mutex};

use b3_platform::AudioSink;
use sdl3::AudioSubsystem;
use sdl3::audio::{AudioFormat, AudioSpec, AudioStreamOwner};

const DEFAULT_SAMPLE_RATE: u32 = 48_000;
const STEREO_CHANNELS: i32 = 2;

struct AudioSinkInner {
    /// Bound playback stream when an audio device is open; `None` in headless/dummy fallback.
    stream: Option<AudioStreamOwner>,
    /// Count of samples accepted (useful for diagnostics and tests).
    samples_accepted: u64,
    /// Last non-fatal error encountered while opening/pushing audio.
    last_error: Option<String>,
}

// SAFETY: Access to `AudioStreamOwner` is strictly serialized through `Mutex<AudioSinkInner>`.
// SDL3's `SDL_AudioStream` operations are documented as thread-safe and internally locked.
unsafe impl Send for AudioSinkInner {}

/// Thread-safe SDL3 audio sink accepting interleaved stereo `f32` PCM samples at 48 kHz.
///
/// Uses `SDL_AudioStream` so SDL handles any sample-rate or format conversion between the
/// emulator's 48 kHz stereo `f32` output and the active host audio device without blocking
/// the render thread.
pub struct Sdl3AudioSink {
    sample_rate: u32,
    inner: Arc<Mutex<AudioSinkInner>>,
}

impl Sdl3AudioSink {
    /// Opens a playback `SDL_AudioStream` for stereo `f32` audio at `48_000 Hz`.
    ///
    /// If the audio subsystem or playback device cannot be opened (for example, in restricted
    /// headless CI environments), this falls back gracefully to a non-blocking no-op sink so
    /// the caller can continue running.
    pub fn new(audio: &AudioSubsystem) -> Self {
        Self::with_sample_rate(audio, DEFAULT_SAMPLE_RATE)
    }

    /// Creates a sink targeting a specific source sample rate (stereo `f32`).
    pub fn with_sample_rate(audio: &AudioSubsystem, sample_rate: u32) -> Self {
        let src_spec = AudioSpec {
            freq: Some(sample_rate as i32),
            channels: Some(STEREO_CHANNELS),
            format: Some(AudioFormat::f32_sys()),
        };

        let (stream, last_error) = match audio.open_playback_device(&src_spec) {
            Ok(device) => match device.open_device_stream(Some(&src_spec)) {
                Ok(stream) => {
                    let _ = stream.resume();
                    (Some(stream), None)
                }
                Err(err) => (None, Some(err.to_string())),
            },
            Err(err) => (None, Some(err.to_string())),
        };

        Self {
            sample_rate,
            inner: Arc::new(Mutex::new(AudioSinkInner {
                stream,
                samples_accepted: 0,
                last_error,
            })),
        }
    }

    /// Creates a disconnected no-op sink when the SDL audio subsystem is unavailable.
    pub fn new_null(reason: impl Into<String>) -> Self {
        Self {
            sample_rate: DEFAULT_SAMPLE_RATE,
            inner: Arc::new(Mutex::new(AudioSinkInner {
                stream: None,
                samples_accepted: 0,
                last_error: Some(reason.into()),
            })),
        }
    }

    /// Returns `true` if a live `SDL_AudioStream` is open and bound to a device.
    pub fn has_live_stream(&self) -> bool {
        self.inner
            .lock()
            .map(|guard| guard.stream.is_some())
            .unwrap_or(false)
    }

    /// Returns the total number of `f32` samples accepted via [`AudioSink::push_stereo_f32`].
    pub fn samples_accepted(&self) -> u64 {
        self.inner
            .lock()
            .map(|guard| guard.samples_accepted)
            .unwrap_or(0)
    }

    /// Returns the most recent non-fatal SDL audio error, if any.
    pub fn last_error(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.last_error.clone())
    }
}

impl AudioSink for Sdl3AudioSink {
    fn push_stereo_f32(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        guard.samples_accepted = guard.samples_accepted.saturating_add(samples.len() as u64);
        if let Some(stream) = guard.stream.as_ref()
            && let Err(err) = stream.put_data_f32(samples)
        {
            guard.last_error = Some(err.to_string());
        }
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
}
