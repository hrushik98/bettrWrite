//! The keyboard mapping, and pressing keys through XTEST.

use std::ops::RangeInclusive;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ConnectionExt as _, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, Keycode, Keysym, ModMask, Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::{CURRENT_TIME, NONE};

use crate::platform::PasteKeys;

const SHIFT_KEYS: [Keysym; 2] = [0xffe1, 0xffe2];
const CONTROL_KEYS: [Keysym; 2] = [0xffe3, 0xffe4];
const ALT_KEYS: [Keysym; 2] = [0xffe9, 0xffea];
const SUPER_KEYS: [Keysym; 2] = [0xffeb, 0xffec];
const NUM_LOCK: Keysym = 0xff7f;
const SCROLL_LOCK: Keysym = 0xff14;
const LEFT: Keysym = 0xff51;
const RIGHT: Keysym = 0xff53;

const RELEASE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(PartialEq)]
pub(super) struct Keyboard {
    keycodes: RangeInclusive<Keycode>,
    columns: usize,
    /// `columns` keysyms per keycode: the current layout's plain and shifted symbol, the same
    /// two for the second layout (repeating the first if there is none), then the rest.
    keysyms: Vec<Keysym>,
    /// The keycodes acting as Shift, Lock, Control and Mod1 to Mod5
    modifiers: Vec<Vec<Keycode>>,
}

impl Keyboard {
    pub(super) fn load(conn: &RustConnection) -> Result<Self> {
        let keycodes = conn.setup().min_keycode..=conn.setup().max_keycode;
        let count = keycodes.end() - keycodes.start() + 1;
        let mapping = conn.get_keyboard_mapping(*keycodes.start(), count)?;
        let modifiers = conn.get_modifier_mapping()?.reply()?;
        let mapping = mapping.reply()?;
        Ok(Self {
            keycodes,
            columns: mapping.keysyms_per_keycode.into(),
            keysyms: mapping.keysyms,
            modifiers: modifiers
                .keycodes
                .chunks(modifiers.keycodes_per_modifier().max(1).into())
                .map(|keys| keys.iter().copied().filter(|&key| key != 0).collect())
                .collect(),
        })
    }

    fn keysyms(&self, key: Keycode) -> &[Keysym] {
        let start = usize::from(key - self.keycodes.start()) * self.columns;
        &self.keysyms[start..start + self.columns]
    }

    /// The key for a symbol, and whether it needs Shift.
    pub(super) fn find(&self, keysym: Keysym) -> Option<(Keycode, bool)> {
        [(0, false), (2, false), (1, true), (3, true)]
            .into_iter()
            .find_map(|(column, shift)| {
                let mut keys = self.keycodes.clone();
                let key = keys.find(|&key| self.keysyms(key).get(column) == Some(&keysym))?;
                Some((key, shift))
            })
    }

    /// The key that produces `plain` without Shift while layout number `group` is active.
    fn find_in_group(&self, plain: Keysym, shifted: Keysym, group: usize) -> Option<Keycode> {
        self.keycodes.clone().find(|&key| {
            let keysyms = self.keysyms(key);
            match group {
                0 => keysyms.first() == Some(&plain),
                1 => keysyms.get(2) == Some(&plain),
                // Where the other layouts are depends on the key, so accept only keys that are
                // the same in all of them
                _ => {
                    keysyms.first() == Some(&plain)
                        && keysyms
                            .iter()
                            .all(|&k| k == 0 || k == plain || k == shifted)
                }
            }
        })
    }

    fn unused_key(&self) -> Option<Keycode> {
        self.keycodes.clone().rev().find(|&key| {
            self.keysyms(key).iter().all(|&keysym| keysym == 0)
                && !self.modifiers.iter().flatten().any(|&used| used == key)
        })
    }

    fn mask_of(&self, wanted: &[Keysym]) -> Option<ModMask> {
        let index = self.modifiers.iter().position(|keys| {
            keys.iter()
                .any(|&key| self.keysyms(key).iter().any(|k| wanted.contains(k)))
        })?;
        Some(ModMask::from(1u16 << index))
    }

    pub(super) fn alt(&self) -> ModMask {
        self.mask_of(&ALT_KEYS).unwrap_or(ModMask::M1)
    }

    pub(super) fn super_(&self) -> ModMask {
        self.mask_of(&SUPER_KEYS).unwrap_or(ModMask::M4)
    }

    /// Whether the key only changes what other keys do. The same keysyms as `IsModifierKey` in
    /// Xutil.h: Shift to Hyper, the ISO level and layout keys, Mode_switch and Num_Lock.
    pub(super) fn is_modifier(&self, key: Keycode) -> bool {
        matches!(
            self.keysyms(key).first(),
            Some(0xffe1..=0xffee | 0xfe01..=0xfe13 | 0xff7e | &NUM_LOCK)
        )
    }

    /// Whether the desktop handles the key and apps don't change text because of it: screen
    /// brightness, volume and playback.
    pub(super) fn is_media(&self, key: Keycode) -> bool {
        matches!(
            self.keysyms(key).first(),
            Some(
                0x1008_ff02..=0x1008_ff06
                | 0x1008_ff11..=0x1008_ff17
                | 0x1008_ff31
                | 0x1008_ff3e
                | 0x1008_ff97
                | 0x1008_ffb2,
            )
        )
    }

    /// The modifiers active while these keys are held.
    pub(super) fn mask_of_held(&self, held: impl Fn(Keycode) -> bool) -> ModMask {
        let rows = self.modifiers.iter().enumerate();
        rows.filter(|(_, keys)| keys.iter().any(|&key| held(key)))
            .fold(ModMask::from(0u16), |mask, (index, _)| mask | 1u16 << index)
    }

    /// Caps Lock, Num Lock and Scroll Lock, as far as they are modifiers.
    pub(super) fn locks(&self) -> Vec<ModMask> {
        let mut locks = vec![ModMask::LOCK];
        for keysym in [NUM_LOCK, SCROLL_LOCK] {
            locks.extend(self.mask_of(&[keysym]).filter(|mask| !locks.contains(mask)));
        }
        locks
    }

    /// A key that acts as this modifier, which after remapping need not be the usual one.
    fn modifier_key(&self, modifier: ModMask, usual: &[Keysym]) -> Option<Keycode> {
        let keys = &self.modifiers[u16::from(modifier).trailing_zeros() as usize];
        keys.iter()
            .copied()
            .find(|&key| self.keysyms(key).first().is_some_and(|k| usual.contains(k)))
    }
}

pub(super) fn paste(conn: &RustConnection, root: Window, keys: PasteKeys) -> Result<()> {
    let modifiers = match keys {
        PasteKeys::Normal => &[ModMask::CONTROL][..],
        PasteKeys::Terminal => &[ModMask::CONTROL, ModMask::SHIFT],
    };
    press(conn, root, modifiers, ('v'.into(), 'V'.into()), 1).context("couldn't press paste")
}

pub(super) fn select_back(conn: &RustConnection, root: Window, count: usize) -> Result<()> {
    if count == 0 {
        return Ok(());
    }
    press(conn, root, &[ModMask::SHIFT], (LEFT, LEFT), count)
        .context("couldn't select the new text")
}

pub(super) fn deselect(conn: &RustConnection, root: Window) -> Result<()> {
    press(conn, root, &[], (RIGHT, RIGHT), 1).context("couldn't deselect")
}

/// Press a key `count` times while holding `modifiers`.
fn press(
    conn: &RustConnection,
    root: Window,
    modifiers: &[ModMask],
    (plain, shifted): (Keysym, Keysym),
    count: usize,
) -> Result<()> {
    conn.xtest_get_version(2, 2)
        .context("the X server lacks the XTEST extension")?
        .reply()?;
    let keyboard = Keyboard::load(conn)?;

    let modifier_keys = modifiers
        .iter()
        .map(|&modifier| {
            let usual = match modifier {
                ModMask::SHIFT => SHIFT_KEYS,
                _ => CONTROL_KEYS,
            };
            keyboard
                .modifier_key(modifier, &usual)
                .context("the keyboard layout has no Ctrl or Shift key")
        })
        .collect::<Result<Vec<_>>>()?;

    // Bits 13 and 14 of the state tell the active layout
    let state = conn.query_pointer(root)?.reply()?.mask;
    let group = usize::from(u16::from(state) >> 13 & 3);
    let key = match keyboard.find_in_group(plain, shifted, group) {
        Some(key) => key,
        None => {
            // E.g. a Cyrillic layout is active. Put the symbol on a key that has none, and leave
            // it there: apps look it up when they get around to handling the key press, so
            // taking it away again could break that. The next paste finds and reuses it.
            let key = keyboard
                .unused_key()
                .context("the keyboard layout has no key for it, and no unused key")?;
            conn.change_keyboard_mapping(1, key, 2, &[plain, shifted])?
                .check()?;
            key
        }
    };

    let mut pressed = Pressed { conn, keys: vec![] };
    for key in modifier_keys {
        pressed.press(key)?;
    }
    for _ in 0..count {
        pressed.press(key)?;
        pressed.release_last()?;
    }
    while !pressed.keys.is_empty() {
        pressed.release_last()?;
    }
    Ok(())
}

/// Held modifiers would turn our key press into a different shortcut. Other keys matter too:
/// while the hotkey's own key is down, all key presses still go to whoever grabbed the hotkey.
pub(super) fn wait_for_release(conn: &RustConnection, root: Window) -> Result<()> {
    let keyboard = Keyboard::load(conn)?;
    // Also look at the state, which includes modifiers latched by sticky keys
    let modifiers = u16::from(ModMask::SHIFT | ModMask::CONTROL)
        | u16::from(keyboard.alt() | keyboard.super_());
    let deadline = Instant::now() + RELEASE_TIMEOUT;
    loop {
        let keys = conn.query_keymap()?;
        let state = conn.query_pointer(root)?.reply()?.mask;
        let keys_up = keys.reply()?.keys.iter().all(|&byte| byte == 0);
        if keys_up && u16::from(state) & modifiers == 0 {
            return Ok(());
        }
        if Instant::now() > deadline {
            bail!("a key is still being held down");
        }
        sleep(Duration::from_millis(10));
    }
}

/// Keys we hold down. Releases them when dropped.
struct Pressed<'a> {
    conn: &'a RustConnection,
    keys: Vec<Keycode>,
}

impl Pressed<'_> {
    fn press(&mut self, key: Keycode) -> Result<()> {
        self.keys.push(key);
        self.fake(KEY_PRESS_EVENT, key)
    }

    fn release_last(&mut self) -> Result<()> {
        if let Some(&key) = self.keys.last() {
            self.fake(KEY_RELEASE_EVENT, key)?;
            self.keys.pop();
        }
        Ok(())
    }

    fn fake(&self, event: u8, key: Keycode) -> Result<()> {
        self.conn
            .xtest_fake_input(event, key, CURRENT_TIME, NONE, 0, 0, 0)?
            .check()?;
        Ok(())
    }
}

impl Drop for Pressed<'_> {
    fn drop(&mut self) {
        for &key in self.keys.iter().rev() {
            let _ = self.fake(KEY_RELEASE_EVENT, key);
        }
    }
}
