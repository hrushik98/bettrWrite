//! Selection, clipboard, windows and key presses, per display server.

mod wayland;
mod x11;

use std::time::Duration;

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
    /// Whether the selection was made in the app `window` belongs to. Text can still be selected
    /// in another app, and must not be sent or pasted from here. True if that can't be known.
    fn selection_belongs_to(&self, window: &Window) -> Result<bool>;
    /// Identifies one act of selecting: differs once text is selected again, even the same text.
    /// `None` if that can't be known.
    fn selection_id(&self) -> Result<Option<String>>;
    /// Notice what the user does from now on. Many apps keep reporting a selection after the user
    /// typed or clicked elsewhere, so this is the only way to know that it is still there.
    fn watch_input(&self, hotkeys: &[Hotkey]) -> Result<Box<dyn InputWatch>>;
    /// `None` if the compositor doesn't tell.
    fn active_window(&self) -> Result<Option<Window>>;
    /// Focus a window again after one of ours closed. Returns once it is active, or an error.
    fn activate(&self, window: &Window) -> Result<()>;
    fn clipboard(&self) -> Result<Clipboard>;
    fn clipboard_text(&self) -> Result<Option<String>>;
    /// Returns once the clipboard is owned. The content must outlive this process.
    fn set_clipboard(&self, content: &Clipboard) -> Result<()>;
    fn set_clipboard_text(&self, text: &str) -> Result<()>;
    /// Like `set_clipboard_text`, but can tell whether the app of `window` fetched the text.
    fn offer_text(&self, text: &str, window: Option<&Window>) -> Result<Box<dyn Offer>>;
    /// Wait until the user let go of all keys, or key presses would mix with theirs. Error
    /// after about 3 s.
    fn wait_for_keys(&self) -> Result<()>;
    /// Press the keys right away; call `wait_for_keys` first.
    fn paste(&self, keys: PasteKeys) -> Result<()>;
    /// Press Shift+Left `count` times right away, to select text just pasted.
    fn select_back(&self, count: usize) -> Result<()>;
    /// Press Right, so that nothing is selected and the cursor is at the end of what was.
    fn deselect(&self) -> Result<()>;
}

pub trait InputWatch {
    /// Whether a key or mouse button was pressed since the watch began, up to this moment.
    ///
    /// Doesn't count: releases, scrolling, modifiers alone, volume and media keys, auto-repeat of
    /// keys already held when the watch began, presses of our own hotkeys, input into
    /// bettrWrite's own windows, and keys pressed through the `Platform` that made this watch.
    fn touched(&self) -> Result<bool>;
}

pub trait Offer {
    /// Wait until the app has the whole text. False if it didn't ask for it within `timeout`.
    fn was_fetched(&self, timeout: Duration) -> Result<bool>;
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
