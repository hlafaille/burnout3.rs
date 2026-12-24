//! `b3-platform-sdl3` — SDL3-backed implementation of the platform traits.

use std::fmt;
use std::sync::{Arc, Mutex};

use b3_platform::{AudioSink, GpuDevice, InputSource, PlatformBackend, WindowHost};

pub mod audio;
pub mod gpu;
pub mod input;
pub mod shader_compiler;
pub mod window;

pub use audio::Sdl3AudioSink;
pub use gpu::{Sdl3GpuDevice, select_shader_format_cap};
pub use input::{
    KeySnapshot, Sdl3InputSource, XBOX_ANALOG_A, XBOX_ANALOG_B, XBOX_ANALOG_BLACK,
    XBOX_ANALOG_LEFT_TRIGGER, XBOX_ANALOG_RIGHT_TRIGGER, XBOX_ANALOG_WHITE, XBOX_ANALOG_X,
    XBOX_ANALOG_Y, XBOX_BTN_BACK, XBOX_BTN_DPAD_DOWN, XBOX_BTN_DPAD_LEFT, XBOX_BTN_DPAD_RIGHT,
    XBOX_BTN_DPAD_UP, XBOX_BTN_LEFT_THUMB, XBOX_BTN_RIGHT_THUMB, XBOX_BTN_START,
    map_keys_to_xbox_gamepad,
};
pub use shader_compiler::{
    CompiledShaderArtifact, NagaShaderCompiler, ShaderCompileError, ShaderReflection,
};
pub use window::Sdl3WindowHost;

/// Configuration used to initialize [`Sdl3Backend`].
#[derive(Clone, Debug)]
pub struct Sdl3Config {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub vsync: bool,
}

impl Default for Sdl3Config {
    fn default() -> Self {
        Self {
            title: "Burnout 3".to_owned(),
            width: 1280,
            height: 720,
            vsync: true,
        }
    }
}

/// Error returned when SDL3 initialization fails.
#[derive(Clone, Debug)]
pub struct Sdl3BackendError(pub String);

impl fmt::Display for Sdl3BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Sdl3BackendError {}

/// Aggregate SDL3-backed [`PlatformBackend`].
pub struct Sdl3Backend {
    _sdl: sdl3::Sdl,
    window: Sdl3WindowHost,
    gpu: Sdl3GpuDevice,
    audio: Sdl3AudioSink,
    input: Sdl3InputSource,
}

// SAFETY: All sub-components implement `Send` and SDL3 context initialization stays bound
// to this owner.
unsafe impl Send for Sdl3Backend {}

impl Sdl3Backend {
    /// Initializes SDL3 video, event pump, window, `SDL_GPU` device, `SDL_AudioStream` sink,
    /// and `SDL_Gamepad` input source with keyboard fallback.
    pub fn new(cfg: Sdl3Config) -> Result<Self, Sdl3BackendError> {
        let sdl = sdl3::init()
            .map_err(|err| Sdl3BackendError(format!("failed to initialize SDL3: {err}")))?;
        let video = sdl
            .video()
            .map_err(|err| Sdl3BackendError(format!("failed to initialize SDL3 video: {err}")))?;
        let event_pump = sdl
            .event_pump()
            .map_err(|err| Sdl3BackendError(format!("failed to acquire SDL3 event pump: {err}")))?;

        let keys = Arc::new(Mutex::new(KeySnapshot::default()));
        let window = Sdl3WindowHost::new(
            &video,
            event_pump,
            &cfg.title,
            cfg.width,
            cfg.height,
            Arc::clone(&keys),
        )?;

        let gpu = Sdl3GpuDevice::new(&video, window.raw_window());

        let audio = match sdl.audio() {
            Ok(audio_sub) => Sdl3AudioSink::new(&audio_sub),
            Err(err) => Sdl3AudioSink::new_null(format!("audio subsystem unavailable: {err}")),
        };

        let gamepad = sdl.gamepad().ok();
        let input = Sdl3InputSource::new(gamepad, keys);

        Ok(Self {
            _sdl: sdl,
            window,
            gpu,
            audio,
            input,
        })
    }
}

impl PlatformBackend for Sdl3Backend {
    fn window(&self) -> &dyn WindowHost {
        &self.window
    }

    fn window_mut(&mut self) -> &mut dyn WindowHost {
        &mut self.window
    }

    fn gpu(&self) -> &dyn GpuDevice {
        &self.gpu
    }

    fn gpu_mut(&mut self) -> &mut dyn GpuDevice {
        &mut self.gpu
    }

    fn audio(&self) -> &dyn AudioSink {
        &self.audio
    }

    fn input(&self) -> &dyn InputSource {
        &self.input
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdl3_audio_and_input_work_under_dummy_drivers() {
        sdl3::hint::set("SDL_VIDEODRIVER", "dummy");
        sdl3::hint::set("SDL_AUDIODRIVER", "dummy");

        if let Ok(sdl) = sdl3::init() {
            let sink = match sdl.audio() {
                Ok(audio) => Sdl3AudioSink::new(&audio),
                Err(err) => Sdl3AudioSink::new_null(err.to_string()),
            };
            assert_eq!(sink.sample_rate(), 48_000);
            let samples = vec![0.25_f32; 1024];
            sink.push_stereo_f32(&samples);
            assert_eq!(sink.samples_accepted(), 1024);
        } else {
            // Even when SDL cannot initialize in a minimal sandbox, verify the fallback sink works.
            let sink = Sdl3AudioSink::new_null("SDL init unavailable");
            sink.push_stereo_f32(&[0.0_f32; 1024]);
            assert_eq!(sink.samples_accepted(), 1024);
        }

        // Verify WASD / Space / Enter / Backspace keyboard-to-Xbox mapping deterministically.
        let keys = KeySnapshot {
            w: true,
            a: true,
            space: true,
            enter: true,
            backspace: true,
            ..KeySnapshot::default()
        };
        let state = map_keys_to_xbox_gamepad(&keys);
        assert_eq!(state.thumb_lx, -32_767);
        assert_eq!(state.thumb_ly, 32_767);
        assert_eq!(state.analog_buttons[XBOX_ANALOG_RIGHT_TRIGGER], 255);
        assert_eq!(state.analog_buttons[XBOX_ANALOG_A], 255);
        assert_eq!(state.buttons & XBOX_BTN_START, XBOX_BTN_START);
        assert_eq!(state.buttons & XBOX_BTN_BACK, XBOX_BTN_BACK);
        // A MUST live in analog_buttons[0], NOT in digital buttons bit 0 (DPad Up).
        assert_eq!(state.buttons & XBOX_BTN_DPAD_UP, 0);

        // Verify Arrows + Shift mapping.
        let arrow_keys = KeySnapshot {
            down: true,
            right: true,
            shift: true,
            ..KeySnapshot::default()
        };
        let arrow_state = map_keys_to_xbox_gamepad(&arrow_keys);
        assert_eq!(arrow_state.thumb_lx, 32_767);
        assert_eq!(arrow_state.thumb_ly, -32_767);
        assert_eq!(arrow_state.analog_buttons[XBOX_ANALOG_X], 255);
        assert_eq!(arrow_state.analog_buttons[XBOX_ANALOG_LEFT_TRIGGER], 255);
    }
}
