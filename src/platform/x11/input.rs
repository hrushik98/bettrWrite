//! Noticing key and button presses, whichever window they go to.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{
    self, ConnectionExt as _, Device, DeviceId, EventMask as DeviceEvents, RawKeyPressEvent,
    XIEventMask,
};
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask, Keycode, Mapping,
    ModMask, Window,
};
use x11rb::rust_connection::RustConnection;

use super::keyboard::Keyboard;
use super::{X11, create_window, hotkeys};
use crate::platform::{Hotkey, InputWatch};

/// The class of our own windows, see `src/ui/window.rs`.
const OUR_CLASS: &str = "bettrwrite";
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

// Messages to a watch. The X server puts them in order with the events.
const ASK: u32 = 0;
const STOP: u32 = 1;
/// We start pressing keys ourselves.
pub(super) const PRESSING: u32 = 2;
pub(super) const PRESSED: u32 = 3;

pub(super) fn send(x11: &X11, watch: Window, message: u32) -> Result<()> {
    let type_ = x11.atoms.BETTRWRITE_DATA;
    let message = ClientMessageEvent::new(32, watch, type_, [message, 0, 0, 0, 0]);
    x11.conn
        .send_event(false, watch, EventMask::NO_EVENT, message)?;
    x11.conn.flush()?;
    Ok(())
}

/// A thread follows the events, because which window a press goes to must be looked up at once.
pub(super) struct Watch {
    /// Shared with the thread, which is the only one to read from it
    x11: Arc<X11>,
    pub(super) window: Window,
    answers: Receiver<bool>,
}

impl Watch {
    pub(super) fn start(display: Option<&str>, hotkeys: &[Hotkey]) -> Result<Self> {
        let x11 = Arc::new(X11::connect(display)?);
        let conn = &x11.conn;
        if conn
            .extension_information(xinput::X11_EXTENSION_NAME)?
            .is_none()
        {
            bail!("the X server lacks the XInput extension");
        }
        // Before 2.1 there are no raw events while a hotkey or menu grabs the keyboard, and
        // before 2.2 none for touchscreens
        let version = conn.xinput_xi_query_version(2, 2)?.reply()?;
        if (version.major_version, version.minor_version) < (2, 2) {
            bail!("the X server's XInput extension is too old");
        }
        let events = XIEventMask::RAW_KEY_PRESS
            | XIEventMask::RAW_KEY_RELEASE
            | XIEventMask::RAW_BUTTON_PRESS
            | XIEventMask::RAW_TOUCH_BEGIN;
        let events = DeviceEvents {
            deviceid: u16::from(bool::from(Device::ALL_MASTER)),
            mask: vec![events],
        };
        conn.xinput_xi_select_events(x11.root, &[events])?.check()?;
        // For changes of the active window
        let events = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        conn.change_window_attributes(x11.root, &events)?.check()?;
        let window = create_window(conn, x11.root)?;

        let keyboard = Keyboard::load(conn)?;
        let mut state = State {
            hotkeys: Vec::new(),
            hotkey_names: hotkeys.iter().map(|hotkey| hotkey.keys.clone()).collect(),
            ours_active: None,
            touched: false,
            keyboard,
            held: conn.query_keymap()?.reply()?.keys,
            xtest_devices: xtest_devices(conn)?,
            pressing: false,
            x11: x11.clone(),
        };
        state.resolve_hotkeys();
        state.update_active();

        let (sender, answers) = channel();
        thread::spawn(move || state.follow(window, &sender));
        Ok(Self {
            x11,
            window,
            answers,
        })
    }
}

impl InputWatch for Watch {
    fn touched(&self) -> Result<bool> {
        send(&self.x11, self.window, ASK)?;
        self.answers
            .recv_timeout(ANSWER_TIMEOUT)
            .context("lost track of the keyboard and mouse")
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = send(&self.x11, self.window, STOP);
    }
}

struct State {
    x11: Arc<X11>,
    keyboard: Keyboard,
    hotkey_names: Vec<String>,
    hotkeys: Vec<(Keycode, ModMask)>,
    /// One bit per key, like the X server's keymap
    held: [u8; 32],
    /// Whether the active window is ours, or `None` if there is no window manager to tell.
    ours_active: Option<bool>,
    touched: bool,
    xtest_devices: Vec<DeviceId>,
    /// We are pressing keys ourselves right now
    pressing: bool,
}

/// The devices that XTEST presses seem to come from.
fn xtest_devices(conn: &RustConnection) -> Result<Vec<DeviceId>> {
    let devices = conn.xinput_xi_query_device(bool::from(Device::ALL))?;
    let devices = devices.reply()?.infos.into_iter();
    Ok(devices
        .filter(|device| String::from_utf8_lossy(&device.name).contains("XTEST"))
        .map(|device| device.deviceid)
        .collect())
}

impl State {
    /// Returns when told to stop or when the connection breaks, which ends the channel too.
    fn follow(mut self, window: Window, answers: &Sender<bool>) {
        while let Ok(event) = self.x11.conn.wait_for_event() {
            match event {
                Event::XinputRawKeyPress(event) => self.key_pressed(&event),
                Event::XinputRawKeyRelease(event) => {
                    let key = event.detail as usize & 0xff;
                    self.held[key / 8] &= !(1 << (key % 8));
                }
                // 4 to 7 are the scroll wheel
                Event::XinputRawButtonPress(event) if !(4..=7).contains(&event.detail) => {
                    self.clicked();
                }
                Event::XinputRawTouchBegin(_) => self.clicked(),
                Event::PropertyNotify(event) if event.atom == self.x11.atoms._NET_ACTIVE_WINDOW => {
                    self.update_active();
                }
                Event::MappingNotify(event) if event.request != Mapping::POINTER => {
                    if let Ok(keyboard) = Keyboard::load(&self.x11.conn) {
                        self.keyboard = keyboard;
                        self.resolve_hotkeys();
                    }
                }
                Event::ClientMessage(event) if event.window == window => {
                    match event.data.as_data32()[0] {
                        ASK => {
                            let _ = answers.send(self.touched);
                        }
                        STOP => return,
                        message => self.pressing = message == PRESSING,
                    }
                }
                _ => {}
            }
        }
    }

    fn resolve_hotkeys(&mut self) {
        let names = self.hotkey_names.iter();
        self.hotkeys = names
            .filter_map(|name| hotkeys::resolve(&self.keyboard, name).ok())
            .collect();
    }

    /// Done when it changes rather than on a key press. One that closes our window would
    /// otherwise seem to go to the window behind it.
    fn update_active(&mut self) {
        let active = self.x11.ewmh_active_window().unwrap_or_default();
        self.ours_active = active.map(|window| self.is_ours(window));
    }

    fn is_ours(&self, window: Window) -> bool {
        let class = self.x11.window_class(window).unwrap_or_default();
        class.eq_ignore_ascii_case(OUR_CLASS)
    }

    fn is_held(&self, key: Keycode) -> bool {
        self.held[usize::from(key / 8)] & 1 << (key % 8) != 0
    }

    fn key_pressed(&mut self, event: &RawKeyPressEvent) {
        let key = event.detail as Keycode;
        // Auto-repeat, if the X server reports it here at all
        if self.is_held(key) {
            return;
        }
        self.held[usize::from(key / 8)] |= 1 << (key % 8);
        let ours = self.pressing && self.xtest_devices.contains(&event.sourceid);
        if self.touched || ours || self.keyboard.is_modifier(key) || self.keyboard.is_media(key) {
            return;
        }
        let locks = self.keyboard.locks().into_iter();
        let locks = locks.fold(0, |all, lock| all | u16::from(lock));
        let modifiers = u16::from(self.keyboard.mask_of_held(|key| self.is_held(key))) & !locks;
        if self.hotkeys.contains(&(key, ModMask::from(modifiers))) {
            return;
        }
        self.touched = !self.ours_active.unwrap_or_else(|| {
            let focused = self.x11.focused_window().unwrap_or_default();
            focused.is_some_and(|window| self.is_ours(window))
        });
    }

    fn clicked(&mut self) {
        if !self.touched {
            let window = self.x11.window_under_pointer().unwrap_or_default();
            self.touched = !window.is_some_and(|window| self.is_ours(window));
        }
    }
}
