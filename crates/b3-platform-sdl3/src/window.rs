//! SDL3 window host and event pump wrapper.

use std::sync::{Arc, Mutex};

use b3_platform::{WindowControl, WindowHost};
use sdl3::event::Event;
use sdl3::video::Window;
use sdl3::{EventPump, VideoSubsystem};

use crate::Sdl3BackendError;
use crate::input::KeySnapshot;

/// SDL3 window host managing OS events and reporting swapchain dimensions.
pub struct Sdl3WindowHost {
    window: Window,
    event_pump: EventPump,
    keys: Arc<Mutex<KeySnapshot>>,
    fallback_size: (u32, u32),
}

// SAFETY: `Sdl3WindowHost` is only accessed through `&mut self` / `&self` via `WindowHost: Send`
// ownership transfer, and is not `Sync`.
unsafe impl Send for Sdl3WindowHost {}

impl Sdl3WindowHost {
    /// Creates a resizable window and acquires an SDL3 event pump.
    pub fn new(
        video: &VideoSubsystem,
        event_pump: EventPump,
        title: &str,
        width: u32,
        height: u32,
        keys: Arc<Mutex<KeySnapshot>>,
    ) -> Result<Self, Sdl3BackendError> {
        let window = video
            .window(title, width, height)
            .resizable()
            .build()
            .map_err(|err| Sdl3BackendError(format!("failed to create SDL3 window: {err}")))?;

        Ok(Self {
            window,
            event_pump,
            keys,
            fallback_size: (width, height),
        })
    }

    /// Borrows the underlying SDL3 window (used when claiming the window for `SDL_GPU`).
    pub fn raw_window(&self) -> &Window {
        &self.window
    }

    /// Returns a clone of the shared keyboard snapshot updated during [`WindowHost::poll_events`].
    pub fn shared_keys(&self) -> Arc<Mutex<KeySnapshot>> {
        Arc::clone(&self.keys)
    }
}

impl WindowHost for Sdl3WindowHost {
    fn poll_events(&mut self) -> WindowControl {
        let mut control = WindowControl::Continue;
        for event in self.event_pump.poll_iter() {
            match event {
                Event::Quit { .. }
                | Event::Window {
                    win_event: sdl3::event::WindowEvent::CloseRequested,
                    ..
                } => control = WindowControl::Quit,
                Event::KeyDown {
                    keycode: Some(keycode),
                    ..
                } => {
                    if let Ok(mut keys) = self.keys.lock() {
                        keys.apply_keycode(keycode, true);
                    }
                }
                Event::KeyUp {
                    keycode: Some(keycode),
                    ..
                } => {
                    if let Ok(mut keys) = self.keys.lock() {
                        keys.apply_keycode(keycode, false);
                    }
                }
                _ => {}
            }
        }
        control
    }

    fn swapchain_size(&self) -> (u32, u32) {
        let (w, h) = self.window.size_in_pixels();
        if w > 0 && h > 0 {
            (w, h)
        } else {
            self.fallback_size
        }
    }
}
