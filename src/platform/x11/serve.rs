//! Owning the clipboard, in a process of its own because X11 has no storage for it.

use std::cell::Cell;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use x11rb::NONE;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::errors::{ConnectionError, ReplyError};
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, PropMode, Property,
    SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Timestamp, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::{Atoms, X11, connect, create_window, next_event, server_time};
use crate::platform::{Clipboard, Offer};

// The helper's messages, one per line. The last two are followed by the requesting window.
const READY: &str = "ready";
const SENDING: &str = "sending";
const FETCHED: &str = "fetched";

const READY_TIMEOUT: Duration = Duration::from_secs(20);

/// Larger data is sent in chunks of this size.
const MAX_CHUNK: usize = 256 << 10;
/// Give up on a requestor that stops fetching chunks.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(10);

/// After an app fetched the text, wait this long for it to ask for another format.
const MORE_FORMATS_TIMEOUT: Duration = Duration::from_millis(150);

pub(super) struct TextOffer {
    x11: X11,
    window: Option<Window>,
    messages: Receiver<Message>,
    last_paste: Arc<Mutex<Option<Instant>>>,
    fetched: Cell<bool>,
}

impl TextOffer {
    pub(super) fn start(
        content: &Clipboard,
        display: Option<&str>,
        window: Option<Window>,
        last_paste: Arc<Mutex<Option<Instant>>>,
    ) -> Result<Self> {
        Ok(Self {
            x11: X11::connect(display)?,
            window,
            messages: spawn(content, display)?,
            last_paste,
            fetched: Cell::new(false),
        })
    }

    /// Clipboard managers fetch every copy, so not everyone who asks is the app.
    fn is_wanted(&self, requestor: Window) -> Result<bool> {
        match self.window {
            Some(window) => self.x11.same_app(requestor, window),
            None => self.x11.has_app_window(requestor),
        }
    }
}

impl Offer for TextOffer {
    fn was_fetched(&self, timeout: Duration) -> Result<bool> {
        let mut deadline = Instant::now() + timeout;
        // Some apps look at everything that is copied. That isn't the paste yet.
        let pasted_at = *self.last_paste.lock().unwrap();
        let mut fetched = self.fetched.get();
        while !fetched {
            let left = deadline.saturating_duration_since(Instant::now());
            // It also ends if something else was copied, so nobody can fetch our text any more
            let Ok((at, message)) = self.messages.recv_timeout(left) else {
                return Ok(false);
            };
            if pasted_at.is_none_or(|pasted_at| at >= pasted_at)
                && let Some((what, requestor)) = parse_message(&message)
                && self.is_wanted(requestor)?
            {
                fetched = what == FETCHED;
                // It asked in time, so let it finish
                deadline = deadline.max(Instant::now() + TRANSFER_TIMEOUT);
            }
        }
        if !self.fetched.replace(true) {
            let deadline = Instant::now() + 4 * MORE_FORMATS_TIMEOUT;
            while Instant::now() < deadline
                && self.messages.recv_timeout(MORE_FORMATS_TIMEOUT).is_ok()
            {}
        }
        Ok(true)
    }
}

/// A line from the helper, and when it came.
type Message = (Instant, String);

fn parse_message(message: &str) -> Option<(&str, Window)> {
    let (what, requestor) = message.split_once(' ')?;
    Some((what, requestor.parse().ok()?))
}

/// Hand the content to a `serve-clipboard` process, and return once it owns the clipboard.
/// Returns its further messages.
pub(super) fn spawn(content: &Clipboard, display: Option<&str>) -> Result<Receiver<Message>> {
    let mut command = Command::new(program()?);
    command
        .arg("serve-clipboard")
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(display) = display {
        command.env("DISPLAY", display);
    }
    let mut child = command.spawn()?;
    let mut stdin = BufWriter::new(child.stdin.take().unwrap());
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();

    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if sender.send((Instant::now(), line)).is_err() {
                break;
            }
        }
    });
    // If this fails, the child has died and says why on stderr
    let _ = serde_json::to_writer(&mut stdin, content);
    let _ = stdin.flush();
    drop(stdin);

    let first = receiver.recv_timeout(READY_TIMEOUT);
    if first.as_ref().is_ok_and(|(_, line)| line == READY) {
        // Reap it when it exits, in case this process is still around by then
        thread::spawn(move || child.wait());
        return Ok(receiver);
    }
    let _ = child.kill();
    let mut error = String::new();
    let _ = stderr.read_to_string(&mut error);
    let _ = child.wait();
    if first == Err(RecvTimeoutError::Timeout) {
        bail!("the clipboard process didn't start in time");
    }
    bail!("the clipboard process failed: {}", error.trim())
}

#[cfg(not(test))]
fn program() -> std::io::Result<PathBuf> {
    std::env::current_exe()
}

/// The tests run from a directory below the program's. `tests/x11.rs` makes Cargo build it.
#[cfg(test)]
fn program() -> std::io::Result<PathBuf> {
    let test = std::env::current_exe()?;
    let mut programs = test.ancestors().skip(1).map(|dir| dir.join("bettrwrite"));
    Ok(programs.find(|file| file.is_file()).expect("not built"))
}

pub(super) fn serve() -> Result<()> {
    // Leave the terminal, so closing it doesn't kill us. Fails harmlessly if run by hand.
    let _ = rustix::process::setsid();
    // `serde_json::from_reader` takes twice as long, which counts for large images
    let mut json = Vec::new();
    std::io::stdin().read_to_end(&mut json)?;
    let content = serde_json::from_slice(&json).context("couldn't read the clipboard content")?;
    drop(json);
    let mut owner = Owner::new(content)?;
    let mut stdout = std::io::stdout();
    writeln!(stdout, "{READY}")?;
    stdout.flush()?;
    owner.run()?;
    Ok(())
}

struct Item {
    target: Atom,
    type_: Atom,
    data: Vec<u8>,
}

/// Data on its way to a requestor in chunks.
struct Transfer {
    requestor: Window,
    property: Atom,
    item: usize,
    offset: usize,
    last_progress: Instant,
}

struct Owner {
    conn: RustConnection,
    atoms: Atoms,
    since: Timestamp,
    items: Vec<Item>,
    chunk_size: usize,
    transfers: Vec<Transfer>,
    /// To be told to the parent once the requests so far are sent
    messages: Vec<(&'static str, Window)>,
}

impl Owner {
    fn new(content: Clipboard) -> Result<Self> {
        let (conn, root) = connect(None)?;
        let atoms = Atoms::new(&conn)?.reply()?;
        let mut items = Vec::new();
        for item in content {
            let target = conn.intern_atom(false, item.format.as_bytes())?;
            let target = target.reply()?.atom;
            let type_ = if target != atoms.TEXT {
                target
            } else if std::str::from_utf8(&item.data).is_ok() {
                atoms.UTF8_STRING
            } else {
                AtomEnum::STRING.into()
            };
            items.push(Item {
                target,
                type_,
                data: item.data,
            });
        }

        let window = create_window(&conn, root)?;
        let since = server_time(&conn, window)?;
        conn.set_selection_owner(window, atoms.CLIPBOARD, since)?
            .check()?;
        let owner = conn.get_selection_owner(atoms.CLIPBOARD)?.reply()?.owner;
        if owner != window {
            bail!("another program took the clipboard at the same moment");
        }
        // Leave room for the request's header
        let chunk_size = MAX_CHUNK.min(conn.maximum_request_bytes() - 64);
        Ok(Self {
            conn,
            atoms,
            since,
            items,
            chunk_size,
            transfers: Vec::new(),
            messages: Vec::new(),
        })
    }

    /// Requestors can vanish at any time. The errors that causes arrive as `Event::Error`
    /// and are ignored.
    fn run(&mut self) -> Result<(), ConnectionError> {
        let mut replaced = false;
        // Whoever is still fetching the old content gets the rest of it
        while !replaced || !self.transfers.is_empty() {
            let event = if self.transfers.is_empty() {
                self.conn.flush()?;
                Some(self.conn.wait_for_event()?)
            } else {
                next_event(&self.conn, Instant::now() + Duration::from_secs(1))?
            };
            match event {
                Some(Event::SelectionRequest(event)) => self.answer_request(&event)?,
                Some(Event::PropertyNotify(event)) if event.state == Property::DELETE => {
                    self.send_chunk(event.window, event.atom)?
                }
                Some(Event::DestroyNotify(event)) => self
                    .transfers
                    .retain(|transfer| transfer.requestor != event.window),
                Some(Event::SelectionClear(_)) => replaced = true,
                _ => {}
            }
            self.transfers
                .retain(|transfer| transfer.last_progress.elapsed() < TRANSFER_TIMEOUT);
            if !self.messages.is_empty() {
                self.conn.flush()?;
                let mut stdout = std::io::stdout();
                for (what, requestor) in self.messages.drain(..) {
                    // The parent may be gone or not interested
                    let _ = writeln!(stdout, "{what} {requestor}");
                }
                let _ = stdout.flush();
            }
        }
        // Exiting before the X server got the last chunk would cut it off
        let _ = self.conn.sync();
        Ok(())
    }

    fn answer_request(&mut self, request: &SelectionRequestEvent) -> Result<(), ConnectionError> {
        // Old clients may leave the choice of the property to us
        let property = match request.property {
            NONE => request.target,
            property => property,
        };
        let done = if request.target == self.atoms.MULTIPLE {
            request.property != NONE && self.convert_multiple(request.requestor, property)?
        } else {
            self.convert(request.requestor, request.target, property)?
        };
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: if done { property } else { NONE },
        };
        self.conn
            .send_event(false, request.requestor, EventMask::NO_EVENT, notify)?;
        Ok(())
    }

    /// The property lists pairs of target and property.
    fn convert_multiple(
        &mut self,
        requestor: Window,
        property: Atom,
    ) -> Result<bool, ConnectionError> {
        let reply = self
            .conn
            .get_property(false, requestor, property, AtomEnum::ANY, 0, u32::MAX / 4)?
            .reply();
        let reply = match reply {
            Ok(reply) => reply,
            Err(ReplyError::ConnectionError(error)) => return Err(error),
            Err(ReplyError::X11Error(_)) => return Ok(false),
        };
        let Some(values) = reply.value32() else {
            return Ok(false);
        };
        let mut pairs: Vec<Atom> = values.collect();
        for pair in pairs.as_chunks_mut().0 {
            let [target, property] = *pair;
            if !self.convert(requestor, target, property)? {
                *pair = [NONE; 2];
            }
        }
        self.conn
            .change_property32(PropMode::REPLACE, requestor, property, reply.type_, &pairs)?;
        Ok(true)
    }

    /// False if we don't have that target.
    fn convert(
        &mut self,
        requestor: Window,
        target: Atom,
        property: Atom,
    ) -> Result<bool, ConnectionError> {
        let replace = PropMode::REPLACE;
        if target == self.atoms.TARGETS {
            let mut targets = vec![
                self.atoms.TARGETS,
                self.atoms.TIMESTAMP,
                self.atoms.MULTIPLE,
            ];
            targets.extend(self.items.iter().map(|item| item.target));
            self.conn
                .change_property32(replace, requestor, property, AtomEnum::ATOM, &targets)?;
            return Ok(true);
        }
        if target == self.atoms.TIMESTAMP {
            let time = [self.since];
            self.conn
                .change_property32(replace, requestor, property, AtomEnum::INTEGER, &time)?;
            return Ok(true);
        }
        let Some(index) = self.items.iter().position(|item| item.target == target) else {
            return Ok(false);
        };
        let item = &self.items[index];
        if item.data.len() <= self.chunk_size {
            self.conn
                .change_property8(replace, requestor, property, item.type_, &item.data)?;
            self.messages.push((FETCHED, requestor));
            return Ok(true);
        }

        // Watch the requestor first, or we could miss it asking for the first chunk
        let events = EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY;
        self.watch(requestor, events)?;
        let size = [u32::try_from(item.data.len()).unwrap_or(u32::MAX)];
        self.conn
            .change_property32(replace, requestor, property, self.atoms.INCR, &size)?;
        self.transfers
            .retain(|old| (old.requestor, old.property) != (requestor, property));
        self.transfers.push(Transfer {
            requestor,
            property,
            item: index,
            offset: 0,
            last_progress: Instant::now(),
        });
        self.messages.push((SENDING, requestor));
        Ok(true)
    }

    fn watch(&self, window: Window, events: EventMask) -> Result<(), ConnectionError> {
        let attributes = ChangeWindowAttributesAux::new().event_mask(events);
        self.conn.change_window_attributes(window, &attributes)?;
        Ok(())
    }

    /// Continue the transfer to this property, if there is one. An empty chunk ends it.
    fn send_chunk(&mut self, window: Window, property: Atom) -> Result<(), ConnectionError> {
        let Some(index) = self
            .transfers
            .iter()
            .position(|transfer| (transfer.requestor, transfer.property) == (window, property))
        else {
            return Ok(());
        };
        let transfer = &mut self.transfers[index];
        let item = &self.items[transfer.item];
        let rest = &item.data[transfer.offset..];
        let chunk = &rest[..rest.len().min(self.chunk_size)];
        self.conn
            .change_property8(PropMode::REPLACE, window, property, item.type_, chunk)?;
        transfer.offset += chunk.len();
        transfer.last_progress = Instant::now();
        self.messages.push(match chunk {
            [] => (FETCHED, window),
            _ => (SENDING, window),
        });
        if chunk.is_empty() {
            self.transfers.remove(index);
            if !self.transfers.iter().any(|other| other.requestor == window) {
                self.watch(window, EventMask::NO_EVENT)?;
            }
        }
        Ok(())
    }
}
