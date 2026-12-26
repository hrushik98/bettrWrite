use anyhow::{Result, bail};

use super::{Clipboard, PasteKeys, Platform, Window};

pub struct X11;

impl X11 {
    pub fn new() -> Result<Self> {
        bail!("not implemented")
    }
}

impl Platform for X11 {
    fn selection(&self) -> Result<String> {
        bail!("not implemented")
    }
    fn active_window(&self) -> Result<Option<Window>> {
        bail!("not implemented")
    }
    fn activate(&self, _window: &Window) -> Result<()> {
        bail!("not implemented")
    }
    fn clipboard(&self) -> Result<Clipboard> {
        bail!("not implemented")
    }
    fn clipboard_text(&self) -> Result<Option<String>> {
        bail!("not implemented")
    }
    fn set_clipboard(&self, _content: &Clipboard) -> Result<()> {
        bail!("not implemented")
    }
    fn set_clipboard_text(&self, _text: &str) -> Result<()> {
        bail!("not implemented")
    }
    fn paste(&self, _keys: PasteKeys) -> Result<()> {
        bail!("not implemented")
    }
    fn select_back(&self, _count: usize) -> Result<()> {
        bail!("not implemented")
    }
}

pub fn listen(
    _hotkeys: Vec<super::Hotkey>,
    _on_unavailable: &mut dyn FnMut(&super::Hotkey, &str),
    _on_press: &mut dyn FnMut(&super::Hotkey),
) -> Result<()> {
    bail!("not implemented")
}

/// Child process: reads a JSON `Clipboard` on stdin, owns the CLIPBOARD selection, prints
/// `ready`, and serves it until another program copies something.
pub fn serve_clipboard() -> Result<()> {
    bail!("not implemented")
}
