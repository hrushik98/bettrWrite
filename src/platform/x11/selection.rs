//! Reading what other clients selected or copied.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, Property, Window};
use x11rb::{CURRENT_TIME, NONE};

use super::{X11, create_window, next_event};
use crate::platform::{Clipboard, ClipboardItem};

/// How long the owner may take for one answer, or for one chunk of a large one.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);
const TEXT_TIMEOUT: Duration = Duration::from_secs(10);
const TIMESTAMP_TIMEOUT: Duration = Duration::from_secs(1);

// Limits for saving the whole clipboard. Many apps offer one image in a dozen formats and
// convert it on demand, which takes seconds for a large screenshot and blocks the app
// meanwhile. So the formats that matter most are read first, and once there is one image,
// more image formats are only read during the first second.
//
// 5 seconds leave time for the rest if one format runs into `ANSWER_TIMEOUT`. 64 MiB fit a
// large PNG as well as an uncompressed 4K screenshot (33 MB).
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(5);
const MORE_IMAGES_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_BYTES: usize = 64 << 20;

/// Targets that describe the selection or have side effects, instead of holding content.
const META_TARGETS: [&str; 7] = [
    "TARGETS",
    "MULTIPLE",
    "TIMESTAMP",
    "SAVE_TARGETS",
    "DELETE",
    "INSERT_PROPERTY",
    "INSERT_SELECTION",
];

pub(super) struct Answer {
    pub type_: Atom,
    pub format: u8,
    pub data: Vec<u8>,
}

impl X11 {
    /// `None` if nothing is selected, or no text.
    pub(super) fn read_text(&self, selection: Atom) -> Result<Option<String>> {
        if self.selection_owner(selection)? == NONE {
            return Ok(None);
        }
        let deadline = Instant::now() + TEXT_TIMEOUT;
        let utf8 = self.atoms.UTF8_STRING;
        if let Some(answer) = self.convert(selection, utf8, deadline, MAX_BYTES)? {
            let text = String::from_utf8(answer.data).context("the text isn't valid UTF-8")?;
            return Ok(Some(text));
        }
        let latin1 = AtomEnum::STRING.into();
        let answer = self.convert(selection, latin1, deadline, MAX_BYTES)?;
        Ok(answer.map(|answer| from_latin1(&answer.data)))
    }

    pub(super) fn read_clipboard(&self) -> Result<Clipboard> {
        let selection = self.atoms.CLIPBOARD;
        if self.selection_owner(selection)? == NONE {
            return Ok(Vec::new());
        }
        let start = Instant::now();
        let deadline = start + CLIPBOARD_TIMEOUT;

        let mut targets = self.clipboard_targets(deadline)?;
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        targets.sort_by_key(|(_, _, name)| match name.as_str() {
            "UTF8_STRING"
            | "text/html"
            | "text/uri-list"
            | "x-special/gnome-copied-files"
            | "image/png" => 0,
            name if !name.starts_with("image/") => 1,
            _ => 2,
        });

        let mut items = Vec::new();
        let mut bytes_left = MAX_BYTES;
        let mut have_image = false;
        for (position, target, name) in targets {
            let is_image = name.starts_with("image/");
            if is_image && have_image && start.elapsed() > MORE_IMAGES_TIMEOUT {
                continue;
            }
            if Instant::now() > deadline {
                break;
            }
            // Refused, too slow or too large: the other formats may still work
            let Ok(Some(answer)) = self.convert(selection, target, deadline, bytes_left) else {
                continue;
            };
            // `ClipboardItem` can't tell lists of 16 or 32 bit numbers from bytes. Those
            // are window ids and the like, which are useless later anyway.
            if answer.format != 8 {
                continue;
            }
            // For TEXT the owner picks the encoding, which `ClipboardItem` has no room for.
            // These two can be told apart again.
            let text_types = [self.atoms.UTF8_STRING, AtomEnum::STRING.into()];
            if target == self.atoms.TEXT && !text_types.contains(&answer.type_) {
                continue;
            }
            have_image |= is_image;
            bytes_left -= answer.data.len();
            let data = answer.data;
            items.push((position, ClipboardItem { format: name, data }));
        }
        if items.is_empty() {
            bail!("the application that owns it didn't hand over any of its formats");
        }
        items.sort_by_key(|(position, _)| *position);
        Ok(items.into_iter().map(|(_, item)| item).collect())
    }

    /// What the clipboard offers: position in the owner's list, target and its name.
    fn clipboard_targets(&self, deadline: Instant) -> Result<Vec<(usize, Atom, String)>> {
        let selection = self.atoms.CLIPBOARD;
        let answer = self.convert(selection, self.atoms.TARGETS, deadline, MAX_BYTES)?;
        let mut atoms: Vec<Atom> = match answer {
            Some(answer) if answer.format == 32 => {
                let (atoms, _) = answer.data.as_chunks();
                atoms
                    .iter()
                    .map(|&bytes| Atom::from_ne_bytes(bytes))
                    .collect()
            }
            _ => vec![self.atoms.UTF8_STRING, AtomEnum::STRING.into()],
        };
        let mut seen = std::collections::HashSet::new();
        atoms.retain(|&atom| atom != NONE && seen.insert(atom));

        let cookies = atoms
            .iter()
            .map(|&atom| self.conn.get_atom_name(atom))
            .collect::<Result<Vec<_>, _>>()?;
        let mut targets = Vec::new();
        for (position, (atom, cookie)) in atoms.into_iter().zip(cookies).enumerate() {
            let Ok(reply) = cookie.reply() else { continue };
            let Ok(name) = String::from_utf8(reply.name) else {
                continue;
            };
            if !META_TARGETS.contains(&name.as_str()) {
                targets.push((position, atom, name));
            }
        }
        Ok(targets)
    }

    /// When the owner took the selection, together with who that is. `None` if it doesn't say.
    pub(super) fn selection_time(&self, selection: Atom) -> Result<Option<String>> {
        let owner = self.selection_owner(selection)?;
        if owner == NONE {
            return Ok(None);
        }
        let deadline = Instant::now() + TIMESTAMP_TIMEOUT;
        let answer = self.convert(selection, self.atoms.TIMESTAMP, deadline, 4);
        // Some programs, like xclip, answer everything with their text
        Ok(match answer {
            Ok(Some(answer)) if answer.format == 32 && answer.data != [0; 4] => answer
                .data
                .first_chunk()
                .map(|&bytes| format!("{owner} at {}", u32::from_ne_bytes(bytes))),
            _ => None,
        })
    }

    pub(super) fn selection_owner(&self, selection: Atom) -> Result<Window> {
        Ok(self.conn.get_selection_owner(selection)?.reply()?.owner)
    }

    /// Ask the owner of `selection` for one format. `None` if it can't provide that.
    pub(super) fn convert(
        &self,
        selection: Atom,
        target: Atom,
        deadline: Instant,
        max_bytes: usize,
    ) -> Result<Option<Answer>> {
        // A new window each time, so late answers to an abandoned request can't be mistaken
        // for this one's, and the owner notices when we give up on a transfer
        let window = create_window(&self.conn, self.root)?;
        let answer = self.convert_to(window, selection, target, deadline, max_bytes);
        self.conn.destroy_window(window)?;
        self.conn.flush()?;
        answer
    }

    fn convert_to(
        &self,
        window: Window,
        selection: Atom,
        target: Atom,
        deadline: Instant,
        max_bytes: usize,
    ) -> Result<Option<Answer>> {
        let property = self.atoms.BETTRWRITE_DATA;
        self.conn
            .convert_selection(window, selection, target, property, CURRENT_TIME)?;
        let wait_until = deadline.min(Instant::now() + ANSWER_TIMEOUT);
        let notify = loop {
            match next_event(&self.conn, wait_until)? {
                Some(Event::SelectionNotify(event)) if event.requestor == window => break event,
                Some(_) => {}
                None => bail!("the application that owns it didn't answer"),
            }
        };
        if notify.property == NONE {
            return Ok(None);
        }

        let max_length = u32::try_from(max_bytes / 4 + 1)?;
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, max_length)?
            .reply()?;
        if reply.type_ == NONE {
            return Ok(None);
        }
        if reply.type_ != self.atoms.INCR {
            if reply.value.len() > max_bytes || reply.bytes_after > 0 {
                bail!("the data is too large");
            }
            return Ok(Some(Answer {
                type_: reply.type_,
                format: reply.format,
                data: reply.value,
            }));
        }

        // Large data comes in chunks. Deleting the property asks for the next one, and an
        // empty one marks the end.
        let size = reply.value32().and_then(|mut values| values.next());
        if size.is_some_and(|size| size as usize > max_bytes) {
            bail!("the data is too large");
        }
        self.conn.delete_property(window, property)?;
        let mut data = Vec::new();
        let mut wait_until = deadline.min(Instant::now() + ANSWER_TIMEOUT);
        loop {
            match next_event(&self.conn, wait_until)? {
                Some(Event::PropertyNotify(event))
                    if event.window == window
                        && event.atom == property
                        && event.state == Property::NEW_VALUE => {}
                Some(_) => continue,
                None => bail!("the application that owns it stopped sending"),
            }
            let chunk = self
                .conn
                .get_property(true, window, property, AtomEnum::ANY, 0, u32::MAX / 4)?
                .reply()?;
            if chunk.type_ == NONE {
                continue;
            }
            if chunk.value.is_empty() {
                return Ok(Some(Answer {
                    type_: chunk.type_,
                    format: chunk.format,
                    data,
                }));
            }
            data.extend(chunk.value);
            if data.len() > max_bytes {
                bail!("the data is too large");
            }
            wait_until = deadline.min(Instant::now() + ANSWER_TIMEOUT);
        }
    }
}

pub(super) fn from_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}
