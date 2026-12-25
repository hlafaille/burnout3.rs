//! `b3-xbox-xpp` — Xbox gamepad input (XPP / XInput) HLE surface.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use b3_platform::{GamepadState, InputSource};
use b3_runtime::{Abi, DispatchTable, GuestMemory, NativeShimFn, read_stack_arg, return_with_abi};

static VIRTUAL_FRAME: AtomicU64 = AtomicU64::new(0);

/// Advances the virtual frame counter used by `B3_INPUT_SCRIPT`.
pub fn set_virtual_frame(frame: u64) {
    VIRTUAL_FRAME.store(frame, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScriptButton {
    Digital(u16),
    Analog(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScriptEvent {
    start_frame: u64,
    end_frame: u64,
    button: ScriptButton,
}

fn parse_button(name: &str) -> Option<ScriptButton> {
    match name.trim().to_ascii_lowercase().as_str() {
        "up" | "dpad_up" => Some(ScriptButton::Digital(XINPUT_GAMEPAD_DPAD_UP)),
        "down" | "dpad_down" => Some(ScriptButton::Digital(XINPUT_GAMEPAD_DPAD_DOWN)),
        "left" | "dpad_left" => Some(ScriptButton::Digital(XINPUT_GAMEPAD_DPAD_LEFT)),
        "right" | "dpad_right" => Some(ScriptButton::Digital(XINPUT_GAMEPAD_DPAD_RIGHT)),
        "start" => Some(ScriptButton::Digital(XINPUT_GAMEPAD_START)),
        "back" => Some(ScriptButton::Digital(XINPUT_GAMEPAD_BACK)),
        "lthumb" => Some(ScriptButton::Digital(XINPUT_GAMEPAD_LEFT_THUMB)),
        "rthumb" => Some(ScriptButton::Digital(XINPUT_GAMEPAD_RIGHT_THUMB)),
        "a" => Some(ScriptButton::Analog(XINPUT_GAMEPAD_A)),
        "b" => Some(ScriptButton::Analog(XINPUT_GAMEPAD_B)),
        "x" => Some(ScriptButton::Analog(XINPUT_GAMEPAD_X)),
        "y" => Some(ScriptButton::Analog(XINPUT_GAMEPAD_Y)),
        "black" | "rb" => Some(ScriptButton::Analog(XINPUT_GAMEPAD_BLACK)),
        "white" | "lb" => Some(ScriptButton::Analog(XINPUT_GAMEPAD_WHITE)),
        "lt" => Some(ScriptButton::Analog(XINPUT_GAMEPAD_LEFT_TRIGGER)),
        "rt" => Some(ScriptButton::Analog(XINPUT_GAMEPAD_RIGHT_TRIGGER)),
        _ => None,
    }
}

/// Parses `B3_INPUT_SCRIPT`, e.g. `"f450:start,f600:a:12,f750:down:6"`.
fn parse_input_script(spec: &str) -> Vec<ScriptEvent> {
    let mut events = Vec::new();
    for item in spec.split(',') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split(':');
        let Some(frame_str) = parts.next() else {
            continue;
        };
        let Some(btn_str) = parts.next() else {
            continue;
        };
        let Ok(start_frame) = frame_str
            .trim()
            .trim_start_matches(['f', 'F'])
            .parse::<u64>()
        else {
            continue;
        };
        let Some(button) = parse_button(btn_str) else {
            continue;
        };
        let dur = parts
            .next()
            .and_then(|d| d.trim().parse::<u64>().ok())
            .unwrap_or(10)
            .max(1);
        events.push(ScriptEvent {
            start_frame,
            end_frame: start_frame.saturating_add(dur),
            button,
        });
    }
    events
}

fn active_input_script() -> &'static [ScriptEvent] {
    static SCRIPT: OnceLock<Vec<ScriptEvent>> = OnceLock::new();
    SCRIPT.get_or_init(|| {
        std::env::var("B3_INPUT_SCRIPT")
            .ok()
            .map(|s| parse_input_script(&s))
            .unwrap_or_default()
    })
}

fn apply_script_input(frame: u64, base: Option<GamepadState>) -> Option<GamepadState> {
    let script = active_input_script();
    if script.is_empty() {
        return base;
    }
    let mut st = base.unwrap_or_default();
    for ev in script {
        if frame >= ev.start_frame && frame < ev.end_frame {
            match ev.button {
                ScriptButton::Digital(bit) => st.buttons |= bit,
                ScriptButton::Analog(idx) => st.analog_buttons[idx] = 255,
            }
        }
    }
    Some(st)
}

/// Maximum number of Xbox controller ports.
pub const MAX_PORTS: usize = 4;

/// Xbox XInput status returned when an operation succeeds.
pub const ERROR_SUCCESS: u32 = 0;

/// Xbox XInput status returned when no gamepad is connected on a port.
pub const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;

/// Enumeration status indicating all connected devices have been reported.
pub const XDEVICE_ENUMERATION_IDLE: u32 = 0;

/// Base guest handle value allocated for opened Xbox gamepad handles.
pub const XINPUT_HANDLE_BASE: u32 = 0xB300_0100;

/// Digital button bits in Xbox `XINPUT_GAMEPAD.wButtons` (D-Pad, Start, Back, LThumb, RThumb).
pub const XINPUT_GAMEPAD_DPAD_UP: u16 = 0x0001;
pub const XINPUT_GAMEPAD_DPAD_DOWN: u16 = 0x0002;
pub const XINPUT_GAMEPAD_DPAD_LEFT: u16 = 0x0004;
pub const XINPUT_GAMEPAD_DPAD_RIGHT: u16 = 0x0008;
pub const XINPUT_GAMEPAD_START: u16 = 0x0010;
pub const XINPUT_GAMEPAD_BACK: u16 = 0x0020;
pub const XINPUT_GAMEPAD_LEFT_THUMB: u16 = 0x0040;
pub const XINPUT_GAMEPAD_RIGHT_THUMB: u16 = 0x0080;

/// Indices into Xbox `XINPUT_GAMEPAD.bAnalogButtons[0..8]`.
pub const XINPUT_GAMEPAD_A: usize = 0;
pub const XINPUT_GAMEPAD_B: usize = 1;
pub const XINPUT_GAMEPAD_X: usize = 2;
pub const XINPUT_GAMEPAD_Y: usize = 3;
pub const XINPUT_GAMEPAD_BLACK: usize = 4;
pub const XINPUT_GAMEPAD_WHITE: usize = 5;
pub const XINPUT_GAMEPAD_LEFT_TRIGGER: usize = 6;
pub const XINPUT_GAMEPAD_RIGHT_TRIGGER: usize = 7;

/// Guest-layout Xbox `XINPUT_GAMEPAD` structure (18 bytes, packed, little-endian).
///
/// On original Xbox, `buttons` holds only D-Pad, Start, Back, LThumb, and RThumb;
/// `analog_buttons[0..8]` holds `A, B, X, Y, Black, White, LTrigger, RTrigger` (`0..=255`).
#[repr(C, packed)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XInputGamepadGuest {
    pub buttons: u16,
    pub analog_buttons: [u8; 8],
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

impl XInputGamepadGuest {
    /// Converts a platform-agnostic [`GamepadState`] into the guest Xbox layout.
    pub fn from_platform(state: GamepadState) -> Self {
        Self {
            buttons: state.buttons,
            analog_buttons: state.analog_buttons,
            thumb_lx: state.thumb_lx,
            thumb_ly: state.thumb_ly,
            thumb_rx: state.thumb_rx,
            thumb_ry: state.thumb_ry,
        }
    }

    /// Serializes this struct into 18 little-endian bytes for guest memory writes.
    pub fn to_le_bytes(self) -> [u8; 18] {
        let buttons = self.buttons;
        let analog_buttons = self.analog_buttons;
        let thumb_lx = self.thumb_lx;
        let thumb_ly = self.thumb_ly;
        let thumb_rx = self.thumb_rx;
        let thumb_ry = self.thumb_ry;

        let mut buf = [0u8; 18];
        buf[0..2].copy_from_slice(&buttons.to_le_bytes());
        buf[2..10].copy_from_slice(&analog_buttons);
        buf[10..12].copy_from_slice(&thumb_lx.to_le_bytes());
        buf[12..14].copy_from_slice(&thumb_ly.to_le_bytes());
        buf[14..16].copy_from_slice(&thumb_rx.to_le_bytes());
        buf[16..18].copy_from_slice(&thumb_ry.to_le_bytes());
        buf
    }
}

/// Guest-layout Xbox `XINPUT_STATE` structure (22 bytes, packed, little-endian).
#[repr(C, packed)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XInputStateGuest {
    pub packet_number: u32,
    pub gamepad: XInputGamepadGuest,
}

impl XInputStateGuest {
    /// Serializes this struct into 22 little-endian bytes for guest memory writes.
    pub fn to_le_bytes(self) -> [u8; 22] {
        let packet_number = self.packet_number;
        let gamepad = self.gamepad;

        let mut buf = [0u8; 22];
        buf[0..4].copy_from_slice(&packet_number.to_le_bytes());
        buf[4..22].copy_from_slice(&gamepad.to_le_bytes());
        buf
    }
}

const _: () = assert!(core::mem::size_of::<XInputGamepadGuest>() == 18);
const _: () = assert!(core::mem::size_of::<XInputStateGuest>() == 22);

#[derive(Default)]
struct XppState {
    last_connected_mask: u32,
    packet_numbers: [u32; MAX_PORTS],
    last_states: [Option<GamepadState>; MAX_PORTS],
}

impl XppState {
    fn connected_mask(input: &dyn InputSource) -> u32 {
        let mut mask = 0u32;
        for port in 0..MAX_PORTS {
            if input.poll_gamepad(port as u8).is_some()
                || (port == 0 && !active_input_script().is_empty())
            {
                mask |= 1u32 << port;
            }
        }
        mask
    }

    fn handle_to_port(handle: u32) -> Option<usize> {
        let port = handle.checked_sub(XINPUT_HANDLE_BASE)?;
        if (port as usize) < MAX_PORTS {
            Some(port as usize)
        } else {
            None
        }
    }

    fn poll_state(&mut self, input: &dyn InputSource, port: usize) -> Option<XInputStateGuest> {
        let raw = input.poll_gamepad(port as u8);
        let current = if port == 0 {
            apply_script_input(VIRTUAL_FRAME.load(Ordering::Relaxed), raw)?
        } else {
            raw?
        };
        if self.last_states[port] != Some(current) {
            self.packet_numbers[port] = self.packet_numbers[port].wrapping_add(1);
            self.last_states[port] = Some(current);
        }
        Some(XInputStateGuest {
            packet_number: self.packet_numbers[port],
            gamepad: XInputGamepadGuest::from_platform(current),
        })
    }
}

fn write_default_capabilities(mem: &GuestMemory, cap_ptr: u32) -> Result<(), b3_runtime::MemFault> {
    // Xbox XINPUT_CAPABILITIES is 28 bytes: SubType (1 byte = GAMEPAD), Reserved (1 byte),
    // In (18 bytes), Out (8 bytes).
    let mut buf = [0u8; 28];
    buf[0] = 0x01; // XINPUT_DEVSUBTYPE_GC_GAMEPAD
    // Supported digital buttons.
    let digital_mask: u16 = XINPUT_GAMEPAD_DPAD_UP
        | XINPUT_GAMEPAD_DPAD_DOWN
        | XINPUT_GAMEPAD_DPAD_LEFT
        | XINPUT_GAMEPAD_DPAD_RIGHT
        | XINPUT_GAMEPAD_START
        | XINPUT_GAMEPAD_BACK
        | XINPUT_GAMEPAD_LEFT_THUMB
        | XINPUT_GAMEPAD_RIGHT_THUMB;
    buf[2..4].copy_from_slice(&digital_mask.to_le_bytes());
    // Supported analog face buttons and triggers.
    buf[4..12].fill(0xFF);
    // Thumbstick precision bits.
    buf[12..14].copy_from_slice(&0xFFFFu16.to_le_bytes());
    buf[14..16].copy_from_slice(&0xFFFFu16.to_le_bytes());
    buf[16..18].copy_from_slice(&0xFFFFu16.to_le_bytes());
    buf[18..20].copy_from_slice(&0xFFFFu16.to_le_bytes());
    mem.write_bytes(cap_ptr, &buf)
}

/// Registers all 10 `XPP` (Xbox gamepad input) native shims into `table`.
pub fn register_all(table: &mut DispatchTable, input: Arc<dyn InputSource>) {
    let state = Arc::new(Mutex::new(XppState::default()));

    // 1. void XInitDevices(DWORD dwPreAllocTypeCount, PXDEVICE_PREALLOC_TYPE PreAllocTypes)
    table.register_intentional_stub("xpp::XInitDevices", Abi::Stdcall { stack_bytes: 8 }, 0);

    // 2. DWORD XGetDevices(PXPP_DEVICE_TYPE DeviceType)
    {
        let input = Arc::clone(&input);
        let state = Arc::clone(&state);
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let mask = XppState::connected_mask(input.as_ref());
            if let Ok(mut guard) = state.lock() {
                guard.last_connected_mask = mask;
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, mask)?;
            Ok(())
        });
        table.register_native_symbol("xpp::XGetDevices", shim);
    }

    // 3. BOOL XGetDeviceChanges(PXPP_DEVICE_TYPE DeviceType, PDWORD pdwInsertions, PDWORD pdwRemovals)
    {
        let input = Arc::clone(&input);
        let state = Arc::clone(&state);
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let insertions_ptr = read_stack_arg(ctx, mem, 1)?;
            let removals_ptr = read_stack_arg(ctx, mem, 2)?;
            let current = XppState::connected_mask(input.as_ref());
            let prev = state
                .lock()
                .map(|mut g| {
                    let old = g.last_connected_mask;
                    g.last_connected_mask = current;
                    old
                })
                .unwrap_or(0);
            let insertions = current & !prev;
            let removals = prev & !current;
            if insertions_ptr != 0 {
                mem.write_u32(insertions_ptr, insertions)?;
            }
            if removals_ptr != 0 {
                mem.write_u32(removals_ptr, removals)?;
            }
            let changed = u32::from(insertions != 0 || removals != 0);
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, changed)?;
            Ok(())
        });
        table.register_native_symbol("xpp::XGetDeviceChanges", shim);
    }

    // 4. HANDLE XInputOpen(PXPP_DEVICE_TYPE DeviceType, DWORD dwPort, DWORD dwSlot, PXINPUT_POLLING_PARAMETERS pPollingParameters)
    {
        let input = Arc::clone(&input);
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let port = read_stack_arg(ctx, mem, 1)?;
            let handle = if (port as usize) < MAX_PORTS
                && (input.poll_gamepad(port as u8).is_some()
                    || (port == 0 && !active_input_script().is_empty()))
            {
                XINPUT_HANDLE_BASE + port
            } else {
                0
            };
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, handle)?;
            Ok(())
        });
        table.register_native_symbol("xpp::XInputOpen", shim);
    }

    // 5. void XInputClose(HANDLE hDevice)
    table.register_intentional_stub("xpp::XInputClose", Abi::Stdcall { stack_bytes: 4 }, 0);

    // 6. DWORD XInputGetState(HANDLE hDevice, PXINPUT_STATE pState)
    {
        let input = Arc::clone(&input);
        let state = Arc::clone(&state);
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let handle = read_stack_arg(ctx, mem, 0)?;
            let state_ptr = read_stack_arg(ctx, mem, 1)?;
            let status = match XppState::handle_to_port(handle) {
                Some(port) => {
                    let snapshot = state
                        .lock()
                        .ok()
                        .and_then(|mut g| g.poll_state(input.as_ref(), port));
                    match snapshot {
                        Some(guest_state) => {
                            if state_ptr != 0 {
                                mem.write_bytes(state_ptr, &guest_state.to_le_bytes())?;
                            }
                            ERROR_SUCCESS
                        }
                        None => ERROR_DEVICE_NOT_CONNECTED,
                    }
                }
                None => ERROR_DEVICE_NOT_CONNECTED,
            };
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, status)?;
            Ok(())
        });
        table.register_native_symbol("xpp::XInputGetState", shim);
    }

    // 7. DWORD XInputSetState(HANDLE hDevice, PXINPUT_FEEDBACK pFeedback)
    {
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let handle = read_stack_arg(ctx, mem, 0)?;
            let status = if XppState::handle_to_port(handle).is_some() {
                ERROR_SUCCESS
            } else {
                ERROR_DEVICE_NOT_CONNECTED
            };
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, status)?;
            Ok(())
        });
        table.register_native_symbol("xpp::XInputSetState", shim);
    }

    // 8. DWORD XInputGetCapabilities(HANDLE hDevice, PXINPUT_CAPABILITIES pCapabilities)
    {
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            let handle = read_stack_arg(ctx, mem, 0)?;
            let cap_ptr = read_stack_arg(ctx, mem, 1)?;
            let status = if XppState::handle_to_port(handle).is_some() {
                if cap_ptr != 0 {
                    write_default_capabilities(mem, cap_ptr)?;
                }
                ERROR_SUCCESS
            } else {
                ERROR_DEVICE_NOT_CONNECTED
            };
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, status)?;
            Ok(())
        });
        table.register_native_symbol("xpp::XInputGetCapabilities", shim);
    }

    // 9. DWORD XGetDeviceEnumerationStatus(void)
    table.register_intentional_stub(
        "xpp::XGetDeviceEnumerationStatus",
        Abi::Stdcall { stack_bytes: 0 },
        XDEVICE_ENUMERATION_IDLE,
    );

    // 10. DWORD XInputPoll(HANDLE hDevice)
    table.register_intentional_stub(
        "xpp::XInputPoll",
        Abi::Stdcall { stack_bytes: 4 },
        ERROR_SUCCESS,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::CpuContext;

    struct MockInput {
        port0: Mutex<Option<GamepadState>>,
    }

    impl MockInput {
        fn new(initial: Option<GamepadState>) -> Self {
            Self {
                port0: Mutex::new(initial),
            }
        }

        fn set_port0(&self, state: Option<GamepadState>) {
            *self.port0.lock().unwrap() = state;
        }
    }

    impl InputSource for MockInput {
        fn poll_gamepad(&self, port: u8) -> Option<GamepadState> {
            if port == 0 {
                *self.port0.lock().unwrap()
            } else {
                None
            }
        }
    }

    #[test]
    fn xinput_get_state_writes_xbox_analog_buttons_and_increments_packet() {
        let mem = GuestMemory::new();
        let mut table = DispatchTable::new();
        let input = Arc::new(MockInput::new(Some(GamepadState::default())));
        register_all(&mut table, Arc::clone(&input) as Arc<dyn InputSource>);

        let x_init = table.alloc_synthetic_thunk("xpp::XInitDevices");
        let x_get_devices = table.alloc_synthetic_thunk("xpp::XGetDevices");
        let x_get_changes = table.alloc_synthetic_thunk("xpp::XGetDeviceChanges");
        let x_open = table.alloc_synthetic_thunk("xpp::XInputOpen");
        let x_get_state = table.alloc_synthetic_thunk("xpp::XInputGetState");
        let x_set_state = table.alloc_synthetic_thunk("xpp::XInputSetState");
        let x_get_caps = table.alloc_synthetic_thunk("xpp::XInputGetCapabilities");
        let x_enum_status = table.alloc_synthetic_thunk("xpp::XGetDeviceEnumerationStatus");
        let x_poll = table.alloc_synthetic_thunk("xpp::XInputPoll");
        let x_close = table.alloc_synthetic_thunk("xpp::XInputClose");

        let mut ctx = CpuContext::new(0x0010_0000, 0x0030_0000);

        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 8 },
                    x_init,
                    &[0, 0]
                )
                .unwrap(),
            0
        );

        let devices = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                x_get_devices,
                &[0],
            )
            .unwrap();
        assert_eq!(devices, 0x0001);

        let ins_va = 0x0020_0000;
        let rem_va = 0x0020_0004;
        let changed = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 12 },
                x_get_changes,
                &[0, ins_va, rem_va],
            )
            .unwrap();
        assert_eq!(changed, 0);
        assert_eq!(mem.read_u32(ins_va).unwrap(), 0);
        assert_eq!(mem.read_u32(rem_va).unwrap(), 0);

        let handle = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 16 },
                x_open,
                &[0, 0, 0, 0],
            )
            .unwrap();
        assert_eq!(handle, XINPUT_HANDLE_BASE);

        // First poll captures initial default state -> packet_number == 1.
        let state_va = 0x0020_0100;
        let status = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                x_get_state,
                &[handle, state_va],
            )
            .unwrap();
        assert_eq!(status, ERROR_SUCCESS);
        let pkt1 = mem.read_u32(state_va).unwrap();
        assert_eq!(pkt1, 1);

        // Polling unchanged state keeps packet_number unchanged.
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                x_get_state,
                &[handle, state_va],
            )
            .unwrap();
        assert_eq!(mem.read_u32(state_va).unwrap(), pkt1);

        // Press A (analog_buttons[0] = 255) and D-Pad Up (digital bit 0x0001).
        let mut pressed = GamepadState::default();
        pressed.buttons = XINPUT_GAMEPAD_DPAD_UP;
        pressed.analog_buttons[XINPUT_GAMEPAD_A] = 255;
        pressed.thumb_lx = 1234;
        input.set_port0(Some(pressed));

        let status = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                x_get_state,
                &[handle, state_va],
            )
            .unwrap();
        assert_eq!(status, ERROR_SUCCESS);

        let mut raw = [0u8; 22];
        mem.read_bytes(state_va, &mut raw).unwrap();
        let pkt2 = u32::from_le_bytes(raw[0..4].try_into().unwrap());
        let w_buttons = u16::from_le_bytes(raw[4..6].try_into().unwrap());
        let a_analog = raw[6];
        let lx = i16::from_le_bytes(raw[14..16].try_into().unwrap());

        assert!(pkt2 > pkt1);
        assert_eq!(w_buttons, XINPUT_GAMEPAD_DPAD_UP);
        assert_eq!(a_analog, 255);
        assert_eq!(lx, 1234);

        // Verify remaining registered endpoints.
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 8 },
                    x_set_state,
                    &[handle, 0]
                )
                .unwrap(),
            ERROR_SUCCESS
        );
        let cap_va = 0x0020_0200;
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 8 },
                    x_get_caps,
                    &[handle, cap_va]
                )
                .unwrap(),
            ERROR_SUCCESS
        );
        assert_eq!(mem.read_u8(cap_va).unwrap(), 1);
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 0 },
                    x_enum_status,
                    &[]
                )
                .unwrap(),
            XDEVICE_ENUMERATION_IDLE
        );
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 4 },
                    x_poll,
                    &[handle]
                )
                .unwrap(),
            ERROR_SUCCESS
        );
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 4 },
                    x_close,
                    &[handle]
                )
                .unwrap(),
            0
        );

        // Disconnected port returns ERROR_DEVICE_NOT_CONNECTED.
        input.set_port0(None);
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 8 },
                    x_get_state,
                    &[handle, state_va]
                )
                .unwrap(),
            ERROR_DEVICE_NOT_CONNECTED
        );
    }

    #[test]
    fn parse_input_script_handles_frames_buttons_and_durations() {
        let events = parse_input_script("f450:start, f600:a:12, 750:down:4, bad:entry");
        assert_eq!(events.len(), 3);
        assert_eq!(
            events[0],
            ScriptEvent {
                start_frame: 450,
                end_frame: 460,
                button: ScriptButton::Digital(XINPUT_GAMEPAD_START),
            }
        );
        assert_eq!(
            events[1],
            ScriptEvent {
                start_frame: 600,
                end_frame: 612,
                button: ScriptButton::Analog(XINPUT_GAMEPAD_A),
            }
        );
        assert_eq!(
            events[2],
            ScriptEvent {
                start_frame: 750,
                end_frame: 754,
                button: ScriptButton::Digital(XINPUT_GAMEPAD_DPAD_DOWN),
            }
        );
    }
}
