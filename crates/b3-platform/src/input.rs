//! Cross-platform gamepad input abstraction.

/// Snapshot of a single Xbox-compatible gamepad's state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GamepadState {
    pub buttons: u16,
    pub analog_buttons: [u8; 8],
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

/// Thread-safe source of gamepad state snapshots.
pub trait InputSource: Send + Sync {
    fn poll_gamepad(&self, port: u8) -> Option<GamepadState>;
}
