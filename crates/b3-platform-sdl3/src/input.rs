//! SDL3 gamepad input source with deterministic keyboard-to-Xbox fallback mapping.

use std::sync::{Arc, Mutex};

use b3_platform::{GamepadState, InputSource};
use sdl3::GamepadSubsystem;
use sdl3::gamepad::{Axis, Button, Gamepad};
use sdl3::keyboard::Keycode;

/// Original Xbox digital button bitmasks (`wButtons`).
pub const XBOX_BTN_DPAD_UP: u16 = 0x0001;
pub const XBOX_BTN_DPAD_DOWN: u16 = 0x0002;
pub const XBOX_BTN_DPAD_LEFT: u16 = 0x0004;
pub const XBOX_BTN_DPAD_RIGHT: u16 = 0x0008;
pub const XBOX_BTN_START: u16 = 0x0010;
pub const XBOX_BTN_BACK: u16 = 0x0020;
pub const XBOX_BTN_LEFT_THUMB: u16 = 0x0040;
pub const XBOX_BTN_RIGHT_THUMB: u16 = 0x0080;

/// Original Xbox analog button indices (`analog_buttons[8]`).
pub const XBOX_ANALOG_A: usize = 0;
pub const XBOX_ANALOG_B: usize = 1;
pub const XBOX_ANALOG_X: usize = 2;
pub const XBOX_ANALOG_Y: usize = 3;
pub const XBOX_ANALOG_BLACK: usize = 4;
pub const XBOX_ANALOG_WHITE: usize = 5;
pub const XBOX_ANALOG_LEFT_TRIGGER: usize = 6;
pub const XBOX_ANALOG_RIGHT_TRIGGER: usize = 7;

const MAX_PORTS: usize = 4;

/// Snapshot of keyboard keys mapped to the virtual Xbox controller fallback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeySnapshot {
    pub w: bool,
    pub a: bool,
    pub s: bool,
    pub d: bool,
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub space: bool,
    pub shift: bool,
    pub enter: bool,
    pub backspace: bool,
}

impl KeySnapshot {
    /// Updates a tracked key state from an SDL3 [`Keycode`].
    pub fn apply_keycode(&mut self, keycode: Keycode, pressed: bool) {
        match keycode {
            Keycode::W => self.w = pressed,
            Keycode::A => self.a = pressed,
            Keycode::S => self.s = pressed,
            Keycode::D => self.d = pressed,
            Keycode::Up => self.up = pressed,
            Keycode::Down => self.down = pressed,
            Keycode::Left => self.left = pressed,
            Keycode::Right => self.right = pressed,
            Keycode::Space => self.space = pressed,
            Keycode::LShift | Keycode::RShift => self.shift = pressed,
            Keycode::Return => self.enter = pressed,
            Keycode::Backspace => self.backspace = pressed,
            _ => {}
        }
    }

    /// Returns `true` if any mapped key is currently held down.
    pub fn any_pressed(&self) -> bool {
        self.w
            || self.a
            || self.s
            || self.d
            || self.up
            || self.down
            || self.left
            || self.right
            || self.space
            || self.shift
            || self.enter
            || self.backspace
    }
}

/// Pure helper mapping keyboard keys to an original Xbox [`GamepadState`].
///
/// Mapping:
/// - `WASD` / Arrow keys: left stick steering & throttle/brake (triggers)
/// - `Space`: Xbox `A` analog button (`analog_buttons[0] = 255`, NOT `buttons`)
/// - `Shift`: drift/brake (`analog_buttons[2] = 255` [X] and `analog_buttons[6] = 255` [LT])
/// - `Enter`: `Start` digital button (`0x0010`)
/// - `Backspace`: `Back` digital button (`0x0020`)
pub fn map_keys_to_xbox_gamepad(keys: &KeySnapshot) -> GamepadState {
    let mut state = GamepadState::default();

    let steer_left = keys.a || keys.left;
    let steer_right = keys.d || keys.right;
    if steer_left && !steer_right {
        state.thumb_lx = -32_767;
    } else if steer_right && !steer_left {
        state.thumb_lx = 32_767;
    }

    let throttle = keys.w || keys.up;
    let brake_reverse = keys.s || keys.down;
    if throttle && !brake_reverse {
        state.thumb_ly = 32_767;
        state.analog_buttons[XBOX_ANALOG_RIGHT_TRIGGER] = 255;
    } else if brake_reverse && !throttle {
        state.thumb_ly = -32_767;
        state.analog_buttons[XBOX_ANALOG_LEFT_TRIGGER] = 255;
    }

    if keys.up {
        state.buttons |= XBOX_BTN_DPAD_UP;
    }
    if keys.down {
        state.buttons |= XBOX_BTN_DPAD_DOWN;
    }
    if keys.left {
        state.buttons |= XBOX_BTN_DPAD_LEFT;
    }
    if keys.right {
        state.buttons |= XBOX_BTN_DPAD_RIGHT;
    }

    if keys.space {
        // Xbox face buttons are pressure-sensitive analog entries; A lives at index 0.
        state.analog_buttons[XBOX_ANALOG_A] = 255;
    }

    if keys.shift {
        state.analog_buttons[XBOX_ANALOG_X] = 255;
        state.analog_buttons[XBOX_ANALOG_LEFT_TRIGGER] = 255;
    }

    if keys.enter {
        state.buttons |= XBOX_BTN_START;
    }
    if keys.backspace {
        state.buttons |= XBOX_BTN_BACK;
    }

    state
}

fn trigger_axis_to_u8(raw: i16) -> u8 {
    if raw <= 0 {
        0
    } else {
        ((i32::from(raw) * 255) / 32_767).clamp(0, 255) as u8
    }
}

fn invert_sdl_stick_y(raw: i16) -> i16 {
    if raw == i16::MIN {
        i16::MAX
    } else {
        -raw
    }
}

fn read_physical_gamepad(pad: &Gamepad) -> GamepadState {
    let mut state = GamepadState::default();

    if pad.button(Button::DPadUp) {
        state.buttons |= XBOX_BTN_DPAD_UP;
    }
    if pad.button(Button::DPadDown) {
        state.buttons |= XBOX_BTN_DPAD_DOWN;
    }
    if pad.button(Button::DPadLeft) {
        state.buttons |= XBOX_BTN_DPAD_LEFT;
    }
    if pad.button(Button::DPadRight) {
        state.buttons |= XBOX_BTN_DPAD_RIGHT;
    }
    if pad.button(Button::Start) {
        state.buttons |= XBOX_BTN_START;
    }
    if pad.button(Button::Back) {
        state.buttons |= XBOX_BTN_BACK;
    }
    if pad.button(Button::LeftStick) {
        state.buttons |= XBOX_BTN_LEFT_THUMB;
    }
    if pad.button(Button::RightStick) {
        state.buttons |= XBOX_BTN_RIGHT_THUMB;
    }

    if pad.button(Button::South) {
        state.analog_buttons[XBOX_ANALOG_A] = 255;
    }
    if pad.button(Button::East) {
        state.analog_buttons[XBOX_ANALOG_B] = 255;
    }
    if pad.button(Button::West) {
        state.analog_buttons[XBOX_ANALOG_X] = 255;
    }
    if pad.button(Button::North) {
        state.analog_buttons[XBOX_ANALOG_Y] = 255;
    }
    if pad.button(Button::RightShoulder) {
        state.analog_buttons[XBOX_ANALOG_BLACK] = 255;
    }
    if pad.button(Button::LeftShoulder) {
        state.analog_buttons[XBOX_ANALOG_WHITE] = 255;
    }

    state.analog_buttons[XBOX_ANALOG_LEFT_TRIGGER] =
        trigger_axis_to_u8(pad.axis(Axis::TriggerLeft));
    state.analog_buttons[XBOX_ANALOG_RIGHT_TRIGGER] =
        trigger_axis_to_u8(pad.axis(Axis::TriggerRight));

    state.thumb_lx = pad.axis(Axis::LeftX);
    state.thumb_ly = invert_sdl_stick_y(pad.axis(Axis::LeftY));
    state.thumb_rx = pad.axis(Axis::RightX);
    state.thumb_ry = invert_sdl_stick_y(pad.axis(Axis::RightY));

    state
}

fn merge_gamepad_states(primary: GamepadState, fallback: GamepadState) -> GamepadState {
    let mut merged = primary;
    merged.buttons |= fallback.buttons;
    for i in 0..8 {
        merged.analog_buttons[i] = merged.analog_buttons[i].max(fallback.analog_buttons[i]);
    }
    if merged.thumb_lx == 0 {
        merged.thumb_lx = fallback.thumb_lx;
    }
    if merged.thumb_ly == 0 {
        merged.thumb_ly = fallback.thumb_ly;
    }
    if merged.thumb_rx == 0 {
        merged.thumb_rx = fallback.thumb_rx;
    }
    if merged.thumb_ry == 0 {
        merged.thumb_ry = fallback.thumb_ry;
    }
    merged
}

struct GamepadStateInner {
    gamepad_subsystem: Option<GamepadSubsystem>,
    keys: Arc<Mutex<KeySnapshot>>,
}

// SAFETY: Access to `GamepadSubsystem` is strictly serialized by `Mutex`.
unsafe impl Send for GamepadStateInner {}

/// Thread-safe SDL3 input source merging physical `SDL_Gamepad` state with keyboard fallback.
pub struct Sdl3InputSource {
    inner: Mutex<GamepadStateInner>,
}

impl Sdl3InputSource {
    /// Creates an input source backed by the optional SDL3 gamepad subsystem and a shared
    /// keyboard snapshot updated by [`crate::Sdl3WindowHost::poll_events`].
    pub fn new(gamepad_subsystem: Option<GamepadSubsystem>, keys: Arc<Mutex<KeySnapshot>>) -> Self {
        Self {
            inner: Mutex::new(GamepadStateInner {
                gamepad_subsystem,
                keys,
            }),
        }
    }
}

impl InputSource for Sdl3InputSource {
    fn poll_gamepad(&self, port: u8) -> Option<GamepadState> {
        if usize::from(port) >= MAX_PORTS {
            return None;
        }

        let guard = self.inner.lock().ok()?;
        let physical = guard.gamepad_subsystem.as_ref().and_then(|subsystem| {
            let ids = subsystem.gamepads().ok()?;
            let id = *ids.get(usize::from(port))?;
            let pad = subsystem.open(id).ok()?;
            Some(read_physical_gamepad(&pad))
        });

        let keyboard = if port == 0 {
            guard
                .keys
                .lock()
                .ok()
                .map(|k| map_keys_to_xbox_gamepad(&k))
                .unwrap_or_default()
        } else {
            GamepadState::default()
        };

        match physical {
            Some(pad) => Some(merge_gamepad_states(pad, keyboard)),
            None if port == 0 => Some(keyboard),
            None => None,
        }
    }
}
