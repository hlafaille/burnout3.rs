//! 64-voice software audio mixer modeling Xbox DirectSound buffers.

use crate::adpcm::{AdpcmError, decode_xbox_adpcm_stream};

/// Maximum number of concurrent voices supported by the mixer.
pub const MAX_VOICES: usize = 64;

/// Output sample rate of the mixer in Hz.
pub const MIXER_SAMPLE_RATE: u32 = 48_000;

/// Converts DirectSound volume/attenuation in hundredths of a decibel (millibels)
/// to a linear amplitude multiplier.
///
/// - `<= -10_000` => `0.0` (silence)
/// - `>= 0` => `1.0` (unity gain)
/// - otherwise => `10^(millibels / 2000)`
pub fn db_hundredths_to_gain(millibels: i32) -> f32 {
    if millibels <= -10_000 {
        0.0
    } else if millibels >= 0 {
        1.0
    } else {
        10.0_f32.powf(millibels as f32 / 2000.0)
    }
}

/// Configuration for allocating a mixer voice.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceConfig {
    pub sample_rate: u32,
    pub channels: usize,
    pub volume_mb: i32,
    pub headroom_mb: i32,
    pub pan_left: f32,
    pub pan_right: f32,
    pub looping: bool,
    pub loop_start: usize,
    pub loop_end: usize,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            sample_rate: MIXER_SAMPLE_RATE,
            channels: 1,
            volume_mb: 0,
            headroom_mb: 0,
            pan_left: 1.0,
            pan_right: 1.0,
            looping: false,
            loop_start: 0,
            loop_end: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct Voice {
    config: VoiceConfig,
    samples: Vec<i16>,
    playing: bool,
    playhead: f64,
    frames_consumed: u64,
}

impl Voice {
    fn frame_count(&self) -> usize {
        if self.config.channels == 0 {
            0
        } else {
            self.samples.len() / self.config.channels
        }
    }

    fn effective_gain(&self) -> f32 {
        let attenuation = self
            .config
            .volume_mb
            .saturating_sub(self.config.headroom_mb.abs());
        db_hundredths_to_gain(attenuation)
    }

    fn sample_frame_f32(&self, frame: usize) -> (f32, f32) {
        let ch = self.config.channels;
        let frames = self.frame_count();
        if ch == 0 || frame >= frames {
            return (0.0, 0.0);
        }
        let base = frame * ch;
        let left = self.samples[base] as f32 / 32_768.0;
        let right = if ch >= 2 {
            self.samples[base + 1] as f32 / 32_768.0
        } else {
            left
        };
        (left, right)
    }
}

/// 64-voice stereo PCM mixer with linear resampling and loop regions.
#[derive(Debug, Default)]
pub struct AudioMixer {
    voices: Vec<Option<Voice>>,
}

impl AudioMixer {
    /// Creates a new empty mixer with `MAX_VOICES` slots.
    pub fn new() -> Self {
        Self {
            voices: vec![None; MAX_VOICES],
        }
    }

    /// Allocates a free voice slot and returns its handle, or `None` if all 64 slots are in use.
    pub fn alloc_voice(&mut self, config: VoiceConfig) -> Option<usize> {
        let slot = self.voices.iter().position(|v| v.is_none())?;
        self.voices[slot] = Some(Voice {
            config,
            samples: Vec::new(),
            playing: false,
            playhead: 0.0,
            frames_consumed: 0,
        });
        Some(slot)
    }

    /// Releases a voice slot.
    pub fn free_voice(&mut self, voice_id: usize) {
        if let Some(slot) = self.voices.get_mut(voice_id) {
            *slot = None;
        }
    }

    /// Loads interleaved signed 16-bit PCM data into a voice and resets its playhead.
    pub fn set_voice_pcm16(&mut self, voice_id: usize, pcm_interleaved: Vec<i16>, channels: usize) {
        if let Some(Some(voice)) = self.voices.get_mut(voice_id) {
            voice.samples = pcm_interleaved;
            voice.config.channels = channels;
            voice.playhead = 0.0;
            voice.frames_consumed = 0;
        }
    }

    /// Appends interleaved signed 16-bit PCM data to a streaming voice FIFO,
    /// compacting already-consumed frames to keep memory bounded.
    pub fn append_voice_pcm16(
        &mut self,
        voice_id: usize,
        pcm_interleaved: &[i16],
        channels: usize,
    ) {
        if let Some(Some(voice)) = self.voices.get_mut(voice_id) {
            let ch = channels.max(1);
            voice.config.channels = ch;
            let consumed = voice.playhead.floor() as usize;
            let total_frames = voice.samples.len() / ch;
            if consumed >= 32_768 || (!voice.playing && consumed >= total_frames) {
                let drain_frames = consumed.min(total_frames);
                let drain_samples = drain_frames * ch;
                if drain_samples > 0 {
                    voice.samples.drain(..drain_samples);
                    voice.playhead = (voice.playhead - drain_frames as f64).max(0.0);
                    voice.frames_consumed = voice.frames_consumed.saturating_add(drain_frames as u64);
                }
            }
            voice.samples.extend_from_slice(pcm_interleaved);
        }
    }

    /// Clears queued PCM samples on a voice and resets its frame counters.
    pub fn clear_voice_pcm(&mut self, voice_id: usize) {
        if let Some(Some(voice)) = self.voices.get_mut(voice_id) {
            voice.samples.clear();
            voice.playhead = 0.0;
            voice.frames_consumed = 0;
            voice.playing = false;
        }
    }

    /// Returns total integer frames consumed on a voice since its last reset.
    pub fn voice_frames_consumed(&self, voice_id: usize) -> u64 {
        self.voices
            .get(voice_id)
            .and_then(|slot| slot.as_ref())
            .map_or(0, |voice| {
                voice.frames_consumed.saturating_add(voice.playhead.floor() as u64)
            })
    }

    /// Decodes Xbox IMA ADPCM block data into a voice and resets its playhead.
    pub fn set_voice_xbox_adpcm(
        &mut self,
        voice_id: usize,
        adpcm_data: &[u8],
        channels: usize,
    ) -> Result<(), AdpcmError> {
        let decoded = decode_xbox_adpcm_stream(adpcm_data, channels)?;
        self.set_voice_pcm16(voice_id, decoded, channels);
        Ok(())
    }

    /// Starts playback on a voice.
    pub fn play_voice(&mut self, voice_id: usize, looping: bool) {
        if let Some(Some(voice)) = self.voices.get_mut(voice_id) {
            voice.config.looping = looping;
            voice.playing = true;
        }
    }

    /// Stops playback on a voice.
    pub fn stop_voice(&mut self, voice_id: usize) {
        if let Some(Some(voice)) = self.voices.get_mut(voice_id) {
            voice.playing = false;
        }
    }

    /// Updates a voice's volume and headroom attenuation in millibels.
    pub fn set_voice_volume(&mut self, voice_id: usize, volume_mb: i32, headroom_mb: i32) {
        if let Some(Some(voice)) = self.voices.get_mut(voice_id) {
            voice.config.volume_mb = volume_mb;
            voice.config.headroom_mb = headroom_mb;
        }
    }

    /// Updates a voice's playback frequency (sample rate in Hz).
    pub fn set_voice_frequency(&mut self, voice_id: usize, sample_rate: u32) {
        if let Some(Some(voice)) = self.voices.get_mut(voice_id) {
            voice.config.sample_rate = sample_rate;
        }
    }

    /// Updates a voice's left/right mixbin gains.
    pub fn set_voice_mixbins(&mut self, voice_id: usize, pan_left: f32, pan_right: f32) {
        if let Some(Some(voice)) = self.voices.get_mut(voice_id) {
            voice.config.pan_left = pan_left;
            voice.config.pan_right = pan_right;
        }
    }

    /// Returns whether the given voice is currently playing.
    pub fn voice_is_playing(&self, voice_id: usize) -> bool {
        self.voices
            .get(voice_id)
            .and_then(|slot| slot.as_ref())
            .is_some_and(|voice| voice.playing)
    }

    /// Returns the integer frame position of the voice playhead.
    pub fn voice_position(&self, voice_id: usize) -> usize {
        self.voices
            .get(voice_id)
            .and_then(|slot| slot.as_ref())
            .map_or(0, |voice| voice.playhead as usize)
    }

    /// Mixes `frames` interleaved stereo `f32` samples (`frames * 2` elements) into `out`,
    /// soft-clamping the result to `-1.0..=1.0`.
    pub fn mix_stereo_f32(&mut self, frames: usize, out: &mut Vec<f32>) {
        out.clear();
        out.resize(frames * 2, 0.0);

        for slot in &mut self.voices {
            let Some(voice) = slot.as_mut() else {
                continue;
            };
            if !voice.playing {
                continue;
            }
            let total_frames = voice.frame_count();
            if total_frames == 0 || voice.config.sample_rate == 0 {
                voice.playing = false;
                continue;
            }

            let step = voice.config.sample_rate as f64 / MIXER_SAMPLE_RATE as f64;
            let gain = voice.effective_gain();
            let gain_l = gain * voice.config.pan_left;
            let gain_r = gain * voice.config.pan_right;

            let loop_start = voice.config.loop_start.min(total_frames.saturating_sub(1));
            let loop_end = if voice.config.loop_end == 0 || voice.config.loop_end > total_frames {
                total_frames
            } else {
                voice.config.loop_end
            };
            let loop_len = loop_end.saturating_sub(loop_start);

            for i in 0..frames {
                let idx0 = voice.playhead.floor() as usize;
                if idx0 >= total_frames {
                    voice.playing = false;
                    break;
                }
                let frac = (voice.playhead - idx0 as f64) as f32;
                let idx1 = if voice.config.looping && loop_len > 0 && idx0 + 1 >= loop_end {
                    loop_start
                } else {
                    (idx0 + 1).min(total_frames - 1)
                };

                let (l0, r0) = voice.sample_frame_f32(idx0);
                let (l1, r1) = voice.sample_frame_f32(idx1);
                let l = l0 + (l1 - l0) * frac;
                let r = r0 + (r1 - r0) * frac;

                out[i * 2] += l * gain_l;
                out[i * 2 + 1] += r * gain_r;

                voice.playhead += step;
                if voice.config.looping && loop_len > 0 {
                    while voice.playhead >= loop_end as f64 {
                        voice.playhead -= loop_len as f64;
                    }
                } else if voice.playhead >= total_frames as f64 {
                    voice.playing = false;
                    break;
                }
            }
        }

        for sample in out.iter_mut() {
            *sample = sample.clamp(-1.0, 1.0);
        }
    }
}
