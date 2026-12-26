use anyhow::{Result, bail};

use super::{Clipboard, PasteKeys, Platform, Window};

pub struct Wayland;

impl Wayland {
    pub fn new() -> Result<Self> {
        bail!("not implemented")
    }
}

impl Platform for Wayland {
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
