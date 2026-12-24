//! Cross-platform window host abstraction.

/// Result of polling window/OS events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowControl {
    Continue,
    Quit,
}

/// Window and swapchain lifecycle host.
pub trait WindowHost: Send {
    fn poll_events(&mut self) -> WindowControl;
    fn swapchain_size(&self) -> (u32, u32);
}
