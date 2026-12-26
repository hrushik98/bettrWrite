//! Selection, clipboard, windows and key presses, per display server.

mod wayland;
mod x11;

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// One clipboard format. X11 calls it a target, Wayland a MIME type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardItem {
    pub format: String,
    pub data: Vec<u8>,
}

/// Every format the clipboard offered, so rich text and images survive a restore.
pub type Clipboard = Vec<ClipboardItem>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub id: String,
    /// Application class or app id, used to recognise terminals
    pub class: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteKeys {
    /// Ctrl+V
    Normal,
    /// Ctrl+Shift+V
    Terminal,
}

pub trait Platform {
    /// The primary selection, byte for byte. Empty string if nothing is selected.
    fn selection(&self) -> Result<String>;
    /// `None` if the compositor doesn't tell.
    fn active_window(&self) -> Result<Option<Window>>;
    /// Focus a window again after one of ours closed. Returns once it is active, or an error.
    fn activate(&self, window: &Window) -> Result<()>;
    fn clipboard(&self) -> Result<Clipboard>;
    fn clipboard_text(&self) -> Result<Option<String>>;
    /// Returns once the clipboard is owned. The content must outlive this process.
    fn set_clipboard(&self, content: &Clipboard) -> Result<()>;
    fn set_clipboard_text(&self, text: &str) -> Result<()>;
    /// Wait for the user to let go of the hotkey's modifiers (error after ~3 s), then paste.
    fn paste(&self, keys: PasteKeys) -> Result<()>;
    /// Like `paste`, but presses Shift+Left `count` times, to select text just pasted.
    fn select_back(&self, count: usize) -> Result<()>;
}

pub fn detect() -> Result<Box<dyn Platform>> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        Ok(Box::new(wayland::Wayland::new()?))
    } else {
        Ok(Box::new(x11::X11::new()?))
    }
}

pub struct Hotkey {
    /// e.g. `ctrl+alt+e`
    pub keys: String,
    /// Arguments for `bettrwrite`, e.g. `["run", "fix"]`
    pub command: Vec<String>,
}

/// Grab the hotkeys and call `on_press` for each press. Hotkeys that can't be grabbed are
/// passed to `on_unavailable` with the reason, and the rest still work.
pub fn listen(
    hotkeys: Vec<Hotkey>,
    on_unavailable: &mut dyn FnMut(&Hotkey, &str),
    on_press: &mut dyn FnMut(&Hotkey),
) -> Result<()> {
    x11::listen(hotkeys, on_unavailable, on_press)
}

/// The hotkeys that can't be used, with the reason. Only right while no daemon is running.
pub fn check_hotkeys(hotkeys: &[Hotkey]) -> Result<Vec<(String, String)>> {
    x11::check_hotkeys(hotkeys)
}

pub fn serve_clipboard() -> Result<()> {
    x11::serve_clipboard()
}
