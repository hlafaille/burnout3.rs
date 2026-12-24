//! `b3-platform` — cross-platform GPU, audio, input, and window traits.

pub mod audio;
pub mod gpu;
pub mod input;
pub mod window;

pub use audio::*;
pub use gpu::*;
pub use input::*;
pub use window::*;

/// Aggregate platform backend exposing window, GPU, audio, and input interfaces.
pub trait PlatformBackend: Send {
    fn window(&self) -> &dyn WindowHost;
    fn window_mut(&mut self) -> &mut dyn WindowHost;
    fn gpu(&self) -> &dyn GpuDevice;
    fn gpu_mut(&mut self) -> &mut dyn GpuDevice;
    fn audio(&self) -> &dyn AudioSink;
    fn input(&self) -> &dyn InputSource;
}
