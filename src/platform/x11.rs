mod hotkeys;
mod input;
mod keyboard;
mod owner;
mod selection;
mod serve;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use x11rb::connection::Connection;
use x11rb::errors::ConnectionError;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    self, AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux,
    EventMask, InputFocus, PropMode, StackMode, Timestamp, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

use super::{Clipboard, ClipboardItem, Hotkey, InputWatch, Offer, PasteKeys, Platform, Window};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        TARGETS,
        MULTIPLE,
        TIMESTAMP,
        INCR,
        TEXT,
        UTF8_STRING,
        BETTRWRITE_DATA,
        _NET_ACTIVE_WINDOW,
        _NET_CLIENT_LIST,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_WINDOW_TYPE_DOCK,
    }
}

pub struct X11 {
    conn: RustConnection,
    root: xproto::Window,
    atoms: Atoms,
    /// Only set by tests, `None` means `$DISPLAY`
    display: Option<String>,
    /// Windows of our `InputWatch`es, which must not count the keys we press
    watches: Mutex<Vec<xproto::Window>>,
    /// Shared with our `Offer`s
    last_paste: Arc<Mutex<Option<Instant>>>,
}

impl X11 {
    pub fn new() -> Result<Self> {
        Self::connect(None)
    }

    fn connect(display: Option<&str>) -> Result<Self> {
        let (conn, root) = connect(display)?;
        let atoms = Atoms::new(&conn)?.reply()?;
        Ok(Self {
            conn,
            root,
            atoms,
            display: display.map(str::to_owned),
            watches: Mutex::default(),
            last_paste: Arc::default(),
        })
    }

    fn window_property(&self, window: xproto::Window, property: u32) -> Result<Option<u32>> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::WINDOW, 0, 1)?
            .reply()?;
        Ok(reply.value32().and_then(|mut values| values.next()))
    }

    /// The window manager's idea of the active window (0 if none), or `None` if there is no
    /// window manager or it lacks EWMH.
    fn ewmh_active_window(&self) -> Result<Option<xproto::Window>> {
        // The property on the root window can be left over from a window manager that is gone
        let check = self.atoms._NET_SUPPORTING_WM_CHECK;
        let Some(wm) = self.window_property(self.root, check)? else {
            return Ok(None);
        };
        if !matches!(self.window_property(wm, check), Ok(Some(own)) if own == wm) {
            return Ok(None);
        }
        self.window_property(self.root, self.atoms._NET_ACTIVE_WINDOW)
    }

    /// The application window that has the keyboard focus, which itself may be on a child.
    fn focused_window(&self) -> Result<Option<xproto::Window>> {
        let mut window = self.conn.get_input_focus()?.reply()?.focus;
        if window == NONE {
            return Ok(None);
        }
        if window == u32::from(InputFocus::POINTER_ROOT) || window == self.root {
            return self.window_under_pointer();
        }
        loop {
            let class = self.conn.get_property(
                false,
                window,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                0,
                1,
            )?;
            let parent = self.conn.query_tree(window)?.reply()?.parent;
            if class.reply()?.type_ != NONE || parent == self.root || parent == NONE {
                return Ok(Some(window));
            }
            window = parent;
        }
    }

    /// The application window under the pointer, also if it is over the frame around it.
    fn window_under_pointer(&self) -> Result<Option<xproto::Window>> {
        let top = self.conn.query_pointer(self.root)?.reply()?.child;
        if top == NONE {
            return Ok(None);
        }
        // The window manager puts the application's window into one or two of its own
        let mut level = vec![top];
        for _ in 0..3 {
            let mut next = Vec::new();
            for window in level {
                let class = AtomEnum::WM_CLASS;
                let class = self
                    .conn
                    .get_property(false, window, class, AtomEnum::STRING, 0, 1)?;
                let children = self.conn.query_tree(window)?;
                if class.reply().is_ok_and(|class| class.type_ != NONE) {
                    return Ok(Some(window));
                }
                next.extend(
                    children
                        .reply()
                        .map(|tree| tree.children)
                        .unwrap_or_default(),
                );
            }
            level = next;
        }
        Ok(Some(top))
    }

    fn active_window_id(&self) -> Result<Option<xproto::Window>> {
        match self.ewmh_active_window()? {
            Some(window) => Ok(Some(window).filter(|&window| window != NONE)),
            None => self.focused_window(),
        }
    }

    /// Do this, and tell the watches when it began and ended.
    fn press_keys(&self, press: impl FnOnce() -> Result<()>) -> Result<()> {
        self.tell_watches(input::PRESSING)?;
        let result = press();
        self.tell_watches(input::PRESSED)?;
        result
    }

    fn tell_watches(&self, message: u32) -> Result<()> {
        for &window in self.watches.lock().unwrap().iter() {
            // The watch may have ended, but then nobody needs this
            input::send(self, window, message)?;
        }
        Ok(())
    }

    fn window_class(&self, window: xproto::Window) -> Result<String> {
        let reply = self
            .conn
            .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 1024)?
            .reply()?;
        // "instance\0class\0"
        let class = reply.value.split(|&byte| byte == 0).nth(1);
        Ok(selection::from_latin1(class.unwrap_or_default()))
    }
}

impl Platform for X11 {
    fn selection(&self) -> Result<String> {
        let text = self
            .read_text(AtomEnum::PRIMARY.into())
            .context("couldn't read the selected text")?;
        Ok(text.unwrap_or_default())
    }

    fn selection_belongs_to(&self, window: &Window) -> Result<bool> {
        let owner = self.selection_owner(AtomEnum::PRIMARY.into())?;
        // Without an owner nothing is selected, so not in that app either
        if owner == NONE {
            return Ok(false);
        }
        let window = parse_id(window)?;
        Ok(self.same_app(owner, window)? || !self.has_app_window(owner)?)
    }

    fn selection_id(&self) -> Result<Option<String>> {
        self.selection_time(AtomEnum::PRIMARY.into())
    }

    fn watch_input(&self, hotkeys: &[Hotkey]) -> Result<Box<dyn InputWatch>> {
        let watch = input::Watch::start(self.display.as_deref(), hotkeys)
            .context("couldn't watch the keyboard and mouse")?;
        self.watches.lock().unwrap().push(watch.window);
        Ok(Box::new(watch))
    }

    fn active_window(&self) -> Result<Option<Window>> {
        let Some(id) = self.active_window_id()? else {
            return Ok(None);
        };
        Ok(Some(Window {
            id: id.to_string(),
            // The window may just have closed
            class: self.window_class(id).unwrap_or_default(),
        }))
    }

    fn activate(&self, window: &Window) -> Result<()> {
        let id = parse_id(window)?;
        if self.conn.get_window_attributes(id)?.reply().is_err() {
            bail!("the window was closed");
        }
        if let Some(active) = self.ewmh_active_window()? {
            let helper = create_window(&self.conn, self.root)?;
            let time = server_time(&self.conn, helper);
            self.conn.destroy_window(helper)?;
            // 2: from a pager, so the window manager doesn't treat it as stealing the focus
            let message = ClientMessageEvent::new(
                32,
                id,
                self.atoms._NET_ACTIVE_WINDOW,
                [2, time?, active, 0, 0],
            );
            let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
            self.conn
                .send_event(false, self.root, mask, message)?
                .check()?;
        } else {
            let raise = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
            self.conn.configure_window(id, &raise)?.check()?;
            self.conn
                .set_input_focus(InputFocus::PARENT, id, CURRENT_TIME)?
                .check()
                .context("couldn't focus the window")?;
        }

        let deadline = Instant::now() + Duration::from_secs(1);
        while self.active_window_id()? != Some(id) {
            if Instant::now() > deadline {
                bail!("the window didn't become active");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    fn clipboard(&self) -> Result<Clipboard> {
        self.read_clipboard().context("couldn't save the clipboard")
    }

    fn clipboard_text(&self) -> Result<Option<String>> {
        self.read_text(self.atoms.CLIPBOARD)
            .context("couldn't read the clipboard")
    }

    fn set_clipboard(&self, content: &Clipboard) -> Result<()> {
        if content.is_empty() {
            self.conn
                .set_selection_owner(NONE, self.atoms.CLIPBOARD, CURRENT_TIME)?
                .check()?;
            return Ok(());
        }
        serve::spawn(content, self.display.as_deref()).context("couldn't set the clipboard")?;
        Ok(())
    }

    fn set_clipboard_text(&self, text: &str) -> Result<()> {
        self.set_clipboard(&text_formats(text))
    }

    fn offer_text(&self, text: &str, window: Option<&Window>) -> Result<Box<dyn Offer>> {
        let window = window.map(parse_id).transpose()?;
        let offer = serve::TextOffer::start(
            &text_formats(text),
            self.display.as_deref(),
            window,
            self.last_paste.clone(),
        );
        let offer = offer.context("couldn't set the clipboard")?;
        Ok(Box::new(offer))
    }

    fn wait_for_keys(&self) -> Result<()> {
        keyboard::wait_for_release(&self.conn, self.root)
    }

    fn paste(&self, keys: PasteKeys) -> Result<()> {
        *self.last_paste.lock().unwrap() = Some(Instant::now());
        self.press_keys(|| keyboard::paste(&self.conn, self.root, keys))
    }

    fn select_back(&self, count: usize) -> Result<()> {
        self.press_keys(|| keyboard::select_back(&self.conn, self.root, count))
    }

    fn deselect(&self) -> Result<()> {
        self.press_keys(|| keyboard::deselect(&self.conn, self.root))
    }
}

fn parse_id(window: &Window) -> Result<xproto::Window> {
    window.id.parse().context("not an X11 window id")
}

fn text_formats(text: &str) -> Clipboard {
    let latin1 = text
        .chars()
        .map(|c| u8::try_from(c).unwrap_or(b'?'))
        .collect();
    let mut content = vec![ClipboardItem {
        format: "STRING".into(),
        data: latin1,
    }];
    for format in [
        "UTF8_STRING",
        "TEXT",
        "text/plain",
        "text/plain;charset=utf-8",
    ] {
        content.push(ClipboardItem {
            format: format.into(),
            data: text.into(),
        });
    }
    content
}

pub fn listen(
    hotkeys: Vec<Hotkey>,
    on_unavailable: &mut dyn FnMut(&Hotkey, &str),
    on_press: &mut dyn FnMut(&Hotkey),
) -> Result<()> {
    hotkeys::listen(None, &hotkeys, on_unavailable, on_press)
}

pub fn check_hotkeys(hotkeys: &[Hotkey]) -> Result<Vec<(String, String)>> {
    hotkeys::check(None, hotkeys)
}

/// Child process: reads a JSON `Clipboard` on stdin, owns the CLIPBOARD selection, prints
/// `ready`, and serves it until another program copies something.
pub fn serve_clipboard() -> Result<()> {
    serve::serve()
}

fn connect(display: Option<&str>) -> Result<(RustConnection, xproto::Window)> {
    let (conn, screen) = x11rb::connect(display).context("couldn't connect to the X server")?;
    let root = conn.setup().roots[screen].root;
    Ok((conn, root))
}

/// An invisible window that gets PropertyNotify events, for talking to other clients.
fn create_window(conn: &RustConnection, root: xproto::Window) -> Result<xproto::Window> {
    let window = conn.generate_id()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?
    .check()?;
    Ok(window)
}

/// The X server's current time. It only tells through events, so cause one on `window`.
fn server_time(conn: &RustConnection, window: xproto::Window) -> Result<Timestamp> {
    let property = AtomEnum::WM_NAME;
    conn.change_property8(PropMode::APPEND, window, property, AtomEnum::STRING, &[])?
        .check()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while let Some(event) = next_event(conn, deadline)? {
        if let Event::PropertyNotify(event) = event
            && event.window == window
        {
            return Ok(event.time);
        }
    }
    bail!("the X server didn't tell the time")
}

/// The next event, or `None` once `deadline` has passed.
fn next_event(conn: &RustConnection, deadline: Instant) -> Result<Option<Event>, ConnectionError> {
    conn.flush()?;
    loop {
        if let Some(event) = conn.poll_for_event()? {
            return Ok(Some(event));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        let timeout = Timespec::try_from(left).ok();
        match poll(
            &mut [PollFd::new(conn.stream(), PollFlags::IN)],
            timeout.as_ref(),
        ) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(std::io::Error::from(error).into()),
        }
    }
}
