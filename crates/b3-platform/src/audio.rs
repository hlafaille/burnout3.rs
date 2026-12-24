//! Cross-platform audio output abstraction.

/// Thread-safe sink for interleaved stereo `f32` PCM samples.
pub trait AudioSink: Send + Sync {
    fn push_stereo_f32(&self, samples: &[f32]);

    fn sample_rate(&self) -> u32 {
        48_000
    }
}
