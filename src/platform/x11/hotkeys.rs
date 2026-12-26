//! Global hotkeys.

use anyhow::{Context, Result};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    ConnectionExt as _, GrabMode, Keycode, Keysym, Mapping, ModMask, Window,
};
use x11rb::rust_connection::RustConnection;

use super::connect;
use super::keyboard::Keyboard;
use crate::platform::Hotkey;

/// A parsed hotkey, independent of the keyboard layout.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Keys {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_: bool,
    pub keysym: Keysym,
}

pub(super) fn parse(text: &str) -> Result<Keys, String> {
    let mut keys = Keys::default();
    let lowercase = text.to_lowercase();
    let mut parts: Vec<&str> = lowercase.split('+').map(str::trim).collect();
    let key = parts.pop().unwrap_or_default();
    for part in parts {
        match part {
            "ctrl" | "control" => keys.ctrl = true,
            "alt" | "mod1" => keys.alt = true,
            "shift" => keys.shift = true,
            "super" | "win" | "windows" | "meta" | "cmd" | "mod4" => keys.super_ = true,
            "" => return Err("a key name is missing. Use `plus` for the + key".into()),
            _ => return Err(format!("unknown modifier `{part}`")),
        }
    }
    keys.keysym = match key {
        "" => return Err("a key name is missing. Use `plus` for the + key".into()),
        "ctrl" | "control" | "alt" | "mod1" | "shift" | "super" | "win" | "windows" | "meta"
        | "cmd" | "mod4" => return Err("it needs a key besides the modifiers".into()),
        _ => parse_key(key).ok_or_else(|| format!("unknown key `{key}`"))?,
    };

    // F1 to F35, Pause, Print and Menu
    let types_nothing = matches!(keys.keysym, 0xffbe..=0xffe0 | 0xff13 | 0xff61 | 0xff67);
    if !(keys.ctrl || keys.alt || keys.super_ || types_nothing) {
        return Err("it needs Ctrl, Alt or Super, or the key couldn't be used normally".into());
    }
    Ok(keys)
}

/// See /usr/include/X11/keysymdef.h for the numbers.
fn parse_key(name: &str) -> Option<Keysym> {
    let mut chars = name.chars();
    if let (Some(char), None) = (chars.next(), chars.next()) {
        return match u32::from(char) {
            code @ (0x21..=0x7e | 0xa1..=0xff) => Some(code),
            code @ 0x100.. => Some(0x0100_0000 | code),
            _ => None,
        };
    }
    if let Some(number) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=35).contains(&number).then(|| 0xffbd + number);
    }
    Some(match name {
        "space" => 0x20,
        "plus" => 0x2b,
        "minus" => 0x2d,
        "comma" => 0x2c,
        "period" | "dot" => 0x2e,
        "slash" => 0x2f,
        "backslash" => 0x5c,
        "semicolon" => 0x3b,
        "apostrophe" | "quote" => 0x27,
        "grave" | "backtick" => 0x60,
        "equal" | "equals" => 0x3d,
        "backspace" => 0xff08,
        "tab" => 0xff09,
        "return" | "enter" => 0xff0d,
        "pause" => 0xff13,
        "escape" | "esc" => 0xff1b,
        "home" => 0xff50,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "pageup" | "page_up" | "pgup" | "prior" => 0xff55,
        "pagedown" | "page_down" | "pgdn" | "next" => 0xff56,
        "end" => 0xff57,
        "print" | "printscreen" | "prtsc" => 0xff61,
        "insert" | "ins" => 0xff63,
        "menu" => 0xff67,
        "delete" | "del" => 0xffff,
        _ => return None,
    })
}

struct Grab {
    key: Keycode,
    modifiers: ModMask,
    /// Index of the hotkey
    hotkey: usize,
}

pub(super) fn listen(
    display: Option<&str>,
    hotkeys: &[Hotkey],
    on_unavailable: &mut dyn FnMut(&Hotkey, &str),
    on_press: &mut dyn FnMut(&Hotkey),
) -> Result<()> {
    let (conn, root) = connect(display)?;
    let mut keyboard = Keyboard::load(&conn)?;
    let mut problems = vec![None; hotkeys.len()];
    let mut grabs = grab_all(
        &conn,
        root,
        &keyboard,
        hotkeys,
        &mut problems,
        on_unavailable,
    )?;

    let mut last_release = None;
    loop {
        match conn.wait_for_event().context("lost the X server")? {
            Event::KeyRelease(event) => last_release = Some((event.detail, event.time)),
            Event::KeyPress(event) => {
                // Auto-repeat looks like the key being released and pressed at the same time
                if last_release == Some((event.detail, event.time)) {
                    continue;
                }
                let locks = keyboard
                    .locks()
                    .into_iter()
                    .fold(0, |all, lock| all | u16::from(lock));
                let modifiers = u16::from(event.state) & 0xff & !locks;
                let grab = grabs.iter().find(|grab| {
                    grab.key == event.detail && u16::from(grab.modifiers) == modifiers
                });
                if let Some(grab) = grab {
                    on_press(&hotkeys[grab.hotkey]);
                }
            }
            Event::MappingNotify(event) if event.request != Mapping::POINTER => {
                // There are many of these at once when the layout changes
                let new = Keyboard::load(&conn)?;
                if new == keyboard {
                    continue;
                }
                for grab in &grabs {
                    ungrab(&conn, root, &keyboard, grab.key, grab.modifiers)?;
                }
                keyboard = new;
                grabs = grab_all(
                    &conn,
                    root,
                    &keyboard,
                    hotkeys,
                    &mut problems,
                    on_unavailable,
                )?;
            }
            _ => {}
        }
    }
}

/// The hotkeys that can't be used, with the reason. Only right while no daemon is running.
pub(super) fn check(display: Option<&str>, hotkeys: &[Hotkey]) -> Result<Vec<(String, String)>> {
    let (conn, root) = connect(display)?;
    let keyboard = Keyboard::load(&conn)?;
    let mut unavailable = Vec::new();
    let mut problems = vec![None; hotkeys.len()];
    let grabs = grab_all(
        &conn,
        root,
        &keyboard,
        hotkeys,
        &mut problems,
        &mut |hotkey, reason| unavailable.push((hotkey.keys.clone(), reason.to_owned())),
    )?;
    for grab in &grabs {
        ungrab(&conn, root, &keyboard, grab.key, grab.modifiers)?;
    }
    // Wait until the server has let go of them, since a daemon is about to grab them
    conn.get_input_focus()?.reply()?;
    Ok(unavailable)
}

/// Reports each problem once, not again whenever the keyboard mapping changes.
fn grab_all(
    conn: &RustConnection,
    root: Window,
    keyboard: &Keyboard,
    hotkeys: &[Hotkey],
    problems: &mut [Option<String>],
    on_unavailable: &mut dyn FnMut(&Hotkey, &str),
) -> Result<Vec<Grab>> {
    let mut grabs: Vec<Grab> = Vec::new();
    for (index, hotkey) in hotkeys.iter().enumerate() {
        let problem = match resolve(keyboard, &hotkey.keys) {
            Err(problem) => Some(problem),
            Ok((key, modifiers)) => {
                let same = grabs
                    .iter()
                    .find(|grab| grab.key == key && grab.modifiers == modifiers);
                if let Some(same) = same {
                    let other = &hotkeys[same.hotkey];
                    Some(format!("already used for `{}`", other.command.join(" ")))
                } else if grab(conn, root, keyboard, key, modifiers)? {
                    grabs.push(Grab {
                        key,
                        modifiers,
                        hotkey: index,
                    });
                    None
                } else {
                    Some("another program already uses it".into())
                }
            }
        };
        if let Some(problem) = &problem
            && problems[index].as_ref() != Some(problem)
        {
            on_unavailable(hotkey, problem);
        }
        problems[index] = problem;
    }
    Ok(grabs)
}

fn resolve(keyboard: &Keyboard, text: &str) -> Result<(Keycode, ModMask), String> {
    let keys = parse(text)?;
    let (key, needs_shift) = keyboard
        .find(keys.keysym)
        .ok_or("the current keyboard layout has no such key")?;
    let mut modifiers = ModMask::from(0u16);
    for (wanted, mask) in [
        (keys.ctrl, ModMask::CONTROL),
        (keys.alt, keyboard.alt()),
        (keys.shift || needs_shift, ModMask::SHIFT),
        (keys.super_, keyboard.super_()),
    ] {
        if wanted {
            modifiers |= mask;
        }
    }
    Ok((key, modifiers))
}

/// Grabs match the modifiers exactly, so grab the key with every combination of locks too.
fn with_locks(keyboard: &Keyboard, modifiers: ModMask) -> Vec<ModMask> {
    let mut all = vec![modifiers];
    for lock in keyboard.locks() {
        let more: Vec<_> = all.iter().map(|&other| other | lock).collect();
        all.extend(more);
    }
    all
}

/// False if another client has the key.
fn grab(
    conn: &RustConnection,
    root: Window,
    keyboard: &Keyboard,
    key: Keycode,
    modifiers: ModMask,
) -> Result<bool> {
    for modifiers_and_locks in with_locks(keyboard, modifiers) {
        let result = conn
            .grab_key(
                false,
                root,
                modifiers_and_locks,
                key,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )?
            .check();
        match result {
            Ok(()) => {}
            Err(ReplyError::X11Error(_)) => {
                ungrab(conn, root, keyboard, key, modifiers)?;
                return Ok(false);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

fn ungrab(
    conn: &RustConnection,
    root: Window,
    keyboard: &Keyboard,
    key: Keycode,
    modifiers: ModMask,
) -> Result<()> {
    for modifiers in with_locks(keyboard, modifiers) {
        conn.ungrab_key(key, root, modifiers)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hotkeys() {
        let ctrl_alt = Keys {
            ctrl: true,
            alt: true,
            ..Keys::default()
        };
        let e = 'e'.into();
        for text in [
            "ctrl+alt+e",
            "Control + ALT + E",
            "alt+ctrl+e",
            "mod1+ctrl+e",
        ] {
            assert_eq!(
                parse(text),
                Ok(Keys {
                    keysym: e,
                    ..ctrl_alt
                }),
                "{text}"
            );
        }
        let super_shift = Keys {
            super_: true,
            shift: true,
            keysym: 0x20,
            ..Keys::default()
        };
        for text in ["super+shift+space", "Win+Shift+Space", "mod4+shift+space"] {
            assert_eq!(parse(text), Ok(super_shift), "{text}");
        }
        assert_eq!(parse("ctrl+f5").unwrap().keysym, 0xffc2);
        assert_eq!(parse("F12").unwrap().keysym, 0xffc9);
        assert_eq!(parse("ctrl+plus").unwrap().keysym, 0x2b);
        assert_eq!(parse("ctrl+f").unwrap().keysym, 0x66);
        assert_eq!(parse("ctrl+Ä").unwrap().keysym, 0xe4);
        assert_eq!(parse("ctrl+PgUp").unwrap().keysym, 0xff55);
    }

    #[test]
    fn rejects_bad_hotkeys() {
        for (text, reason) in [
            ("", "missing"),
            ("ctrl+", "missing"),
            ("ctrl++", "plus"),
            ("ctrl+alt", "besides the modifiers"),
            ("hyper+e", "unknown modifier `hyper`"),
            ("ctrl+banana", "unknown key `banana`"),
            ("ctrl+f36", "unknown key"),
            ("e", "needs Ctrl"),
            ("shift+space", "needs Ctrl"),
        ] {
            let error = parse(text).unwrap_err();
            assert!(error.contains(reason), "{text}: {error}");
        }
    }
}
