//! Wayland has no common way to read other windows or press keys, so this drives the usual
//! command line tools: wl-clipboard, wtype or ydotool, and the compositor's own client.

#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{Clipboard, ClipboardItem, Hotkey, InputWatch, Offer, PasteKeys, Platform, Window};

const TEXT: &str = "text/plain;charset=utf-8";
const NO_WL_CLIPBOARD: &str = "Can't use the clipboard. Install the wl-clipboard package.";

pub struct Wayland {
    started: Instant,
}

impl Wayland {
    pub fn new() -> Result<Self> {
        Ok(Self {
            started: Instant::now(),
        })
    }

    /// Hold `modifiers` and press `key` `count` times.
    fn press(&self, modifiers: &[&str], key: &str, count: usize) -> Result<()> {
        // GNOME has no clipboard access for background programs, so wl-copy briefly opens a
        // window to get it. Let the focus return before pressing keys. The same goes for our own
        // windows wherever `activate` can't check.
        if self.active_window()?.is_none() {
            sleep(Duration::from_millis(200));
        }

        let seconds = 5 + count / 50;
        let wtype = run("wtype", &wtype_args(modifiers, key, count), &[], seconds)?;
        if let Some(output) = wtype {
            if output.status.success() {
                return Ok(());
            }
            if !output.message.contains("virtual keyboard") {
                bail!("wtype failed: {}", output.message);
            }
        }

        let Some(help) = run("ydotool", &["help"], &[], 2)? else {
            bail!("Can't press keys. Install the wtype package, or ydotool on GNOME and KDE.");
        };
        // Only the 0.1 series has a recorder. It exits with an error after showing its help.
        let old = help.message.contains("recorder");
        let args = ydotool_args(modifiers, key, count, old);
        match run("ydotool", &args, &[], seconds)? {
            Some(output) if !output.status.success() => bail!(
                "ydotool can't press keys. It needs access to /dev/uinput, and from version 1.0 \
                 a running ydotoold: {}",
                output.message
            ),
            _ => Ok(()),
        }
    }
}

/// Stands in for what Wayland doesn't tell.
struct Unknown;

impl InputWatch for Unknown {
    fn touched(&self) -> Result<bool> {
        Ok(false)
    }
}

impl Offer for Unknown {
    fn was_fetched(&self, _timeout: Duration) -> Result<bool> {
        // Apps usually fetch the text right after the key press
        sleep(Duration::from_secs(1));
        Ok(true)
    }
}

impl Platform for Wayland {
    fn selection(&self) -> Result<String> {
        let data = wl_paste(&["--primary", "--no-newline", "--type", "text"])?;
        String::from_utf8(data.unwrap_or_default()).context("The selected text isn't valid UTF-8")
    }

    fn active_window(&self) -> Result<Option<Window>> {
        // A failure isn't an error: these variables can be left over from an earlier session of
        // another compositor, because systemd's user environment outlives a logout.
        if is_set("SWAYSOCK")
            && let Ok(tree) = query("swaymsg", &["--raw", "--type", "get_tree"])
        {
            return Ok(sway_window(&tree));
        }
        if is_set("HYPRLAND_INSTANCE_SIGNATURE")
            && let Ok(window) = query("hyprctl", &["activewindow", "-j"])
        {
            return Ok(hyprland_window(&window));
        }
        Ok(None)
    }

    fn activate(&self, window: &Window) -> Result<()> {
        // Hyprland's ids are addresses, Sway's are decimal
        if window.id.starts_with("0x") {
            // Version 0.55 introduced Lua, which 0.57 made the only syntax
            let lua = format!("hl.dsp.focus({{window=\"address:{}\"}})", window.id);
            let output = run("hyprctl", &["dispatch", &lua], &[], 2)?;
            if output.is_none_or(|output| output.message != "ok") {
                let address = format!("address:{}", window.id);
                run("hyprctl", &["dispatch", "focuswindow", &address], &[], 2)?;
            }
        } else {
            let focus = format!("[con_id={}] focus", window.id);
            run("swaymsg", &[&focus], &[], 2)?;
        }

        // Whatever went wrong above shows here: the window isn't active
        let start = Instant::now();
        while self.active_window()?.is_none_or(|w| w.id != window.id) {
            if start.elapsed() > Duration::from_secs(1) {
                bail!("The original window couldn't be focused again");
            }
            sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn clipboard(&self) -> Result<Clipboard> {
        let formats = wl_paste(&["--list-types"])?.unwrap_or_default();
        let formats = String::from_utf8_lossy(&formats);
        let Some(format) = most_useful(formats.lines()) else {
            return Ok(Vec::new());
        };
        let data = wl_paste(&["--no-newline", "--type", format])?;
        Ok(data
            .map(|data| ClipboardItem {
                format: format.to_owned(),
                data,
            })
            .into_iter()
            .collect())
    }

    fn clipboard_text(&self) -> Result<Option<String>> {
        let data = wl_paste(&["--no-newline", "--type", "text"])?;
        Ok(data.and_then(|data| String::from_utf8(data).ok()))
    }

    fn set_clipboard(&self, content: &Clipboard) -> Result<()> {
        let Some(format) = most_useful(content.iter().map(|item| item.format.as_str())) else {
            return wl_copy(&["--clear"], &[]);
        };
        let item = content.iter().find(|item| item.format == format).unwrap();
        wl_copy(&["--type", format], &item.data)
    }

    fn set_clipboard_text(&self, text: &str) -> Result<()> {
        wl_copy(&["--type", TEXT], text.as_bytes())
    }

    fn selection_belongs_to(&self, _window: &Window) -> Result<bool> {
        // Unlike on X11, only the focused app can set the selection, but it isn't told apart
        Ok(true)
    }

    fn selection_id(&self) -> Result<Option<String>> {
        Ok(None)
    }

    fn watch_input(&self, _hotkeys: &[Hotkey]) -> Result<Box<dyn InputWatch>> {
        // Wayland doesn't let programs see input meant for others
        Ok(Box::new(Unknown))
    }

    fn offer_text(&self, text: &str, _window: Option<&Window>) -> Result<Box<dyn Offer>> {
        self.set_clipboard_text(text)?;
        Ok(Box::new(Unknown))
    }

    fn wait_for_keys(&self) -> Result<()> {
        // Nothing tells us which modifiers are held, and releasing them ourselves doesn't help:
        // the compositor tracks them per keyboard. Sway keeps wtype's keyboard apart, but
        // Hyprland, GNOME and KDE would add a held Alt to our Ctrl+V. We are started by the
        // hotkey, so allow half a second from then for letting go. Usually the AI took longer.
        sleep(Duration::from_millis(500).saturating_sub(self.started.elapsed()));
        Ok(())
    }

    fn deselect(&self) -> Result<()> {
        self.press(&[], "Right", 1)
    }

    fn paste(&self, keys: PasteKeys) -> Result<()> {
        match keys {
            PasteKeys::Normal => self.press(&["ctrl"], "v", 1),
            PasteKeys::Terminal => {
                // Shift+V types a V on a real keyboard, but a key made by wtype has one symbol
                // only. GNOME's terminal widget, which many terminals use, looks for V, while
                // foot and kitty look for v. Alacritty takes both.
                let class = self.active_window()?.map(|w| w.class).unwrap_or_default();
                let lowercase = class.contains("foot") || class.contains("kitty");
                let key = if lowercase { "v" } else { "V" };
                self.press(&["ctrl", "shift"], key, 1)
            }
        }
    }

    fn select_back(&self, count: usize) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        self.press(&["shift"], "Left", count)
    }
}

/// wl-copy offers a single format, so a restored clipboard keeps only one: copied files, then
/// plain text, then an image. Spreadsheets offer cells as both text and image, while a copied
/// image comes without text. Plain text beats HTML because wl-copy offers any text format as plain
/// text too, so after restoring HTML, most apps would paste the markup.
fn most_useful<'a>(formats: impl Iterator<Item = &'a str> + Clone) -> Option<&'a str> {
    const PREFERRED: [&str; 8] = [
        // Unlike the plain list of files below, this one tells cut from copied
        "x-special/gnome-copied-files",
        "text/uri-list",
        TEXT,
        "UTF8_STRING",
        "text/plain",
        "STRING",
        "image/png",
        "image/",
    ];
    PREFERRED
        .iter()
        .find_map(|preferred| {
            formats.clone().find(|format| {
                format == preferred || preferred.ends_with('/') && format.starts_with(preferred)
            })
        })
        .or_else(|| formats.clone().next())
}

fn wtype_args<'a>(modifiers: &[&'a str], key: &'a str, count: usize) -> Vec<&'a str> {
    let mut args = Vec::new();
    for modifier in modifiers {
        args.extend(["-M", modifier]);
    }
    for _ in 0..count {
        // -k ignores case, but letters can be typed as text
        if key.len() > 1 {
            args.push("-k");
        }
        args.push(key);
    }
    for modifier in modifiers {
        args.extend(["-m", modifier]);
    }
    // GTK 3 overlooks the last key of a keymap when it looks up shortcuts, and wtype's keymap
    // holds only the keys named here. Releasing a key that does nothing adds one after ours.
    args.extend(["-p", "VoidSymbol"]);
    args
}

fn ydotool_args(modifiers: &[&str], key: &str, count: usize, old: bool) -> Vec<String> {
    if old {
        // The delay comes before the first key, while the compositor discovers ydotool's new
        // keyboard, and is then spread over all the keys.
        let delay = (300 + count).to_string();
        let keys = [modifiers, &[key]].concat().join("+");
        let mut args = vec!["key".into(), "--delay".into(), delay];
        args.extend(std::iter::repeat_n(keys, count));
        return args;
    }
    // Key codes from linux/input-event-codes.h. They stand for positions on the keyboard, so V
    // is wrong on layouts that move it, such as Dvorak.
    let code = |key: &str| match key {
        "ctrl" => 29,
        "shift" => 42,
        "v" | "V" => 47,
        "Left" => 105,
        _ => unreachable!("no key code for {key}"),
    };
    let mut args = vec!["key".into(), "--key-delay=5".into()];
    args.extend(modifiers.iter().map(|m| format!("{}:1", code(m))));
    for _ in 0..count {
        args.extend([format!("{}:1", code(key)), format!("{}:0", code(key))]);
    }
    args.extend(modifiers.iter().map(|m| format!("{}:0", code(m))));
    args
}

fn sway_window(node: &Value) -> Option<Window> {
    // An empty workspace can have the focus too, but only windows have a process
    if node["focused"] == true && node["pid"].is_number() {
        let class = node["app_id"]
            .as_str()
            .or_else(|| node["window_properties"]["class"].as_str());
        return Some(Window {
            id: node["id"].to_string(),
            class: class.unwrap_or_default().to_owned(),
        });
    }
    ["nodes", "floating_nodes"]
        .iter()
        .filter_map(|children| node[children].as_array())
        .flatten()
        .find_map(sway_window)
}

fn hyprland_window(window: &Value) -> Option<Window> {
    Some(Window {
        id: window["address"].as_str()?.to_owned(),
        class: window["class"].as_str().unwrap_or_default().to_owned(),
    })
}

fn is_set(variable: &str) -> bool {
    std::env::var_os(variable).is_some_and(|value| !value.is_empty())
}

fn query(tool: &str, args: &[&str]) -> Result<Value> {
    let output = run(tool, args, &[], 2)?.context("not installed")?;
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// `None` if there is nothing to paste in the requested format.
fn wl_paste(args: &[&str]) -> Result<Option<Vec<u8>>> {
    let output = run("wl-paste", args, &[], 3)?.context(NO_WL_CLIPBOARD)?;
    if output.status.success() {
        return Ok(Some(output.stdout));
    }
    // The second and third are from version 2.0
    let nothing = [
        "Nothing is copied",
        "No selection",
        "No suitable type of content copied",
        "Clipboard content is not available",
    ];
    if nothing.iter().any(|n| output.message.contains(n)) {
        return Ok(None);
    }
    bail!("wl-paste failed: {}", output.message)
}

/// wl-copy returns once the compositor has accepted the content, and leaves a process behind
/// that serves it until something else is copied.
fn wl_copy(args: &[&str], data: &[u8]) -> Result<()> {
    let output = run("wl-copy", args, data, 3)?.context(NO_WL_CLIPBOARD)?;
    if !output.status.success() {
        bail!("wl-copy failed: {}", output.message);
    }
    Ok(())
}

struct Output {
    status: ExitStatus,
    stdout: Vec<u8>,
    /// What the tool has to say for itself, on either stream
    message: String,
}

/// `None` if the tool isn't installed.
fn run(
    tool: &str,
    args: &[impl AsRef<OsStr>],
    input: &[u8],
    seconds: usize,
) -> Result<Option<Output>> {
    // wl-paste copies through a child process. `timeout` stops that one too, which killing
    // wl-paste ourselves wouldn't.
    let mut child = Command::new("timeout")
        .args(["--kill-after=1", &seconds.to_string(), tool])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Can't start {tool}"))?;

    // This fails if the tool stops early. Its status and message say why.
    let _ = child.stdin.take().unwrap().write_all(input);
    let mut stdout = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut stdout)?;
    let status = child.wait()?;

    let mut message = String::new();
    // After a success, the wl-copy left in the background still holds stderr open, so reading
    // it would wait until something else is copied
    if !status.success() {
        child.stderr.take().unwrap().read_to_string(&mut message)?;
    }
    if message.trim().is_empty() {
        message = String::from_utf8_lossy(&stdout).into_owned();
    }

    match status.code() {
        Some(127) => Ok(None),
        Some(124 | 137) => bail!("{tool} didn't respond"),
        _ => Ok(Some(Output {
            status,
            stdout,
            message: message.trim().to_owned(),
        })),
    }
}
