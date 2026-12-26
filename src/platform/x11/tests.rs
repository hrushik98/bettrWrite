//! Tests against a private X server. They need Xvfb, in `$XVFB` or the PATH, and some also
//! xclip, xdotool, setxkbmap, xfwm4 and zenity.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread::{self, JoinHandle};

use tempfile::TempDir;
use x11rb::connection::RequestConnection;
use x11rb::protocol::xproto::{
    GrabMode, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, ModMask, Property, SELECTION_NOTIFY_EVENT,
    SelectionNotifyEvent,
};
use x11rb::protocol::xtest::ConnectionExt as _;

use super::*;

const NEXT_LAYOUT: u32 = 0xfe08;

fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
}

/// A private X server, with its clients. Everything is killed at the end of the test.
struct Desktop {
    display: String,
    home: TempDir,
    server: Child,
    clients: Vec<Child>,
}

impl Desktop {
    /// `None` if a needed program isn't installed.
    fn start(programs: &[&str]) -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);

        let xvfb = std::env::var_os("XVFB")
            .map(PathBuf::from)
            .or_else(|| find_program("Xvfb"));
        let Some(xvfb) = xvfb else {
            eprintln!("skipped: no Xvfb in $XVFB or PATH");
            return None;
        };
        if let Some(missing) = programs.iter().find(|name| find_program(name).is_none()) {
            eprintln!("skipped: {missing} is not installed");
            return None;
        }
        for _ in 0..100 {
            let number = std::process::id() + NEXT.fetch_add(1, Ordering::Relaxed);
            let display = format!(":{}", 200 + number % 100);
            // -noreset: keep the keyboard layout when setxkbmap disconnects.
            // -maxbigreqsize: limit requests to 1 MB, so tests with larger data stay fast.
            let mut server = Command::new(&xvfb)
                .args([&display, "-displayfd", "1", "-noreset", "-nolisten", "tcp"])
                .args(["-maxbigreqsize", "1", "-screen", "0", "1024x768x24"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            // It prints the display number when it is ready, or exits if that is taken
            let mut line = String::new();
            BufReader::new(server.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            if !line.is_empty() {
                return Some(Self {
                    display,
                    home: tempfile::tempdir().unwrap(),
                    server,
                    clients: Vec::new(),
                });
            }
            server.wait().unwrap();
        }
        panic!("no free display number");
    }

    fn command(&self, program: &str) -> Command {
        let home = self.home.path();
        let mut command = Command::new(program);
        // Keep away from the real desktop and its configuration
        command
            .env("DISPLAY", &self.display)
            .env("HOME", home)
            .env("XDG_RUNTIME_DIR", home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("LC_ALL", "C.UTF-8")
            .env("GDK_BACKEND", "x11")
            .env("NO_AT_BRIDGE", "1")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("XAUTHORITY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("SESSION_MANAGER")
            .stderr(Stdio::null());
        command
    }

    fn run(&self, program: &str, args: &[&str]) {
        let status = self.command(program).args(args).status().unwrap();
        assert!(status.success(), "{program} {args:?}");
    }

    fn output(&self, program: &str, args: &[&str]) -> Vec<u8> {
        self.command(program).args(args).output().unwrap().stdout
    }

    fn xdotool(&self, args: &[&str]) {
        self.run("xdotool", args);
    }

    fn start_client(&mut self, command: &mut Command) {
        let child = command.stdout(Stdio::null()).spawn().unwrap();
        self.clients.push(child);
    }

    /// Make xclip own a selection.
    fn xclip(&self, selection: &str, target: &str, data: &[u8]) {
        let mut child = self
            .command("xclip")
            .args(["-i", "-selection", selection, "-t", target])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let x11 = self.x11();
        let atom = x11
            .conn
            .intern_atom(false, selection.to_uppercase().as_bytes());
        let atom = atom.unwrap().reply().unwrap().atom;
        let owner = || {
            let cookie = x11.conn.get_selection_owner(atom).unwrap();
            cookie.reply().unwrap().owner
        };
        let old_owner = owner();
        child.stdin.take().unwrap().write_all(data).unwrap();
        assert!(child.wait().unwrap().success());
        // It leaves a child that takes the selection a little later
        wait_for("xclip", || ![NONE, old_owner].contains(&owner()));
    }

    fn x11(&self) -> X11 {
        X11::connect(Some(&self.display)).unwrap()
    }

    fn start_window_manager(&mut self) {
        fs::set_permissions(self.home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let mut command = self.command("dbus-run-session");
        command.args(["--", "xfwm4", "--compositor=off"]);
        self.start_client(&mut command);
        let x11 = self.x11();
        wait_for("xfwm4", || x11.ewmh_active_window().unwrap().is_some());
    }

    /// Open a text editor with this content and wait until it has the focus.
    fn open_editor(&mut self, title: &str, text: &str) -> Window {
        let file = self.home.path().join(title);
        fs::write(&file, text).unwrap();
        let mut command = self.command("dbus-run-session");
        command
            .args(["--", "zenity", "--text-info", "--editable"])
            .arg(format!("--title={title}"))
            .arg(format!("--filename={}", file.display()));
        self.start_client(&mut command);
        let x11 = self.x11();
        let mut window = None;
        wait_for("zenity", || {
            window = x11.active_window().unwrap().filter(|window| {
                let name = self.output("xdotool", &["getwindowname", &window.id]);
                String::from_utf8_lossy(&name).trim() == title
            });
            window.is_some()
        });
        // The window is active a little before the text field is ready
        thread::sleep(Duration::from_millis(700));
        window.unwrap()
    }

    /// Start `tests/gtk_app.py` and wait until it has the focus.
    fn open_app(&mut self, title: &str, text: &str, stall: &str) -> Window {
        let mut command = self.command("python3");
        command.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/gtk_app.py"));
        self.start_client(command.args([title, text, stall]));
        let x11 = self.x11();
        let mut window = None;
        let start = Instant::now();
        wait_for("the GTK app", || {
            // If xfwm4 has only just started on a busy computer, it may keep the focus itself
            if start.elapsed() > Duration::from_secs(5) {
                let class = format!("^{title}$");
                self.output("xdotool", &["search", "--class", &class, "windowactivate"]);
            }
            window = x11.active_window().unwrap().filter(|w| w.class == title);
            window.is_some()
        });
        thread::sleep(Duration::from_millis(500));
        window.unwrap()
    }

    /// Click into the upper or lower field of the GTK app, or scroll there.
    fn click(&self, window: &Window, y: &str, button: &str) {
        self.xdotool(&["mousemove", "--window", &window.id, "50", y]);
        self.xdotool(&["click", button]);
    }

    /// The text in the focused editor, by copying it. Leaves everything selected.
    fn editor_text(&self) -> String {
        let marker = "nothing was copied";
        self.x11().set_clipboard_text(marker).unwrap();
        self.xdotool(&["key", "ctrl+a", "ctrl+c"]);
        let x11 = self.x11();
        let mut text = String::new();
        wait_for("the editor to copy", || {
            text = x11.clipboard_text().unwrap().unwrap_or_default();
            text != marker
        });
        text
    }

    /// Process ids of our clipboard helpers on this display.
    fn helpers(&self) -> Vec<u32> {
        let display = format!("DISPLAY={}", self.display);
        let mut pids = Vec::new();
        for entry in fs::read_dir("/proc").unwrap().flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse() else {
                continue;
            };
            let read = |file| fs::read(entry.path().join(file)).unwrap_or_default();
            let has = |data: Vec<u8>, wanted: &str| {
                data.split(|&byte| byte == 0)
                    .any(|part| part == wanted.as_bytes())
            };
            if has(read("cmdline"), "serve-clipboard") && has(read("environ"), &display) {
                pids.push(pid);
            }
        }
        pids
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // The clients exit once the X server is gone
        let _ = self.server.kill();
        let _ = self.server.wait();
        for client in &mut self.clients {
            let _ = client.wait();
        }
    }
}

fn has_gtk() -> bool {
    let check = "import gi; gi.require_version('Gtk', '3.0')";
    let status = Command::new("python3").args(["-c", check]).status();
    let found = status.is_ok_and(|status| status.success());
    if !found {
        eprintln!("skipped: no GTK 3 for Python");
    }
    found
}

/// A desktop with a window manager, and with what `open_app` needs.
macro_rules! gtk_desktop {
    () => {{
        let mut desktop = desktop!("dbus-run-session", "xfwm4", "python3", "xdotool", "xclip");
        if !has_gtk() {
            return;
        }
        desktop.start_window_manager();
        desktop
    }};
}

macro_rules! desktop {
    ($($program:literal),*) => {
        match Desktop::start(&[$($program),*]) {
            Some(desktop) => desktop,
            None => return,
        }
    };
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn item(format: &str, data: impl Into<Vec<u8>>) -> ClipboardItem {
    ClipboardItem {
        format: format.into(),
        data: data.into(),
    }
}

/// Bytes that differ from chunk to chunk.
fn noise(len: usize) -> Vec<u8> {
    (0..len as u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect()
}

enum Reply {
    Data(Vec<u8>),
    /// Send this number of bytes only after the delay
    Slow(Duration, usize),
    /// Announce a transfer in chunks of this total size
    Incr(u32),
    Never,
}

/// A client that owns `selection` and offers `targets`, with any behaviour. Stops with the
/// X server. Returns the names of the targets it was asked for.
fn own_selection(
    desktop: &Desktop,
    selection: &'static str,
    targets: &'static [&'static str],
    reply: fn(&str) -> Reply,
) -> Receiver<String> {
    let (sender, requests) = channel();
    let (ready, is_ready) = channel();
    let display = desktop.display.clone();
    thread::spawn(move || {
        let (conn, root) = connect(Some(&display)).unwrap();
        let window = create_window(&conn, root).unwrap();
        let atom = |name: &str| {
            let cookie = conn.intern_atom(false, name.as_bytes()).unwrap();
            cookie.reply().unwrap().atom
        };
        conn.set_selection_owner(window, atom(selection), CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
        ready.send(()).unwrap();
        while let Ok(event) = conn.wait_for_event() {
            let Event::SelectionRequest(event) = event else {
                continue;
            };
            let name = conn.get_atom_name(event.target).unwrap().reply().unwrap();
            let name = String::from_utf8(name.name).unwrap();
            let _ = sender.send(name.clone());
            let mut property = event.property;
            if name == "TARGETS" {
                let atoms: Vec<u32> = targets.iter().map(|name| atom(name)).collect();
                conn.change_property32(
                    PropMode::REPLACE,
                    event.requestor,
                    property,
                    AtomEnum::ATOM,
                    &atoms,
                )
                .unwrap();
            } else if targets.contains(&name.as_str()) {
                let mut type_ = event.target;
                let mut format = 8;
                let data = match reply(&name) {
                    Reply::Data(data) => data,
                    Reply::Incr(size) => {
                        type_ = atom("INCR");
                        format = 32;
                        size.to_ne_bytes().to_vec()
                    }
                    Reply::Slow(delay, len) => {
                        thread::sleep(delay);
                        vec![0; len]
                    }
                    Reply::Never => continue,
                };
                conn.change_property(
                    PropMode::REPLACE,
                    event.requestor,
                    property,
                    type_,
                    format,
                    data.len() as u32 / u32::from(format / 8),
                    &data,
                )
                .unwrap();
            } else {
                property = NONE;
            }
            let notify = SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: event.time,
                requestor: event.requestor,
                selection: event.selection,
                target: event.target,
                property,
            };
            conn.send_event(false, event.requestor, EventMask::NO_EVENT, notify)
                .unwrap();
            conn.flush().unwrap();
        }
    });
    is_ready.recv().unwrap();
    requests
}

#[test]
fn reads_the_selection() {
    let desktop = desktop!("xclip");
    let x11 = desktop.x11();
    assert_eq!(x11.selection().unwrap(), "");

    for text in [
        "two\nlines",
        "newlines\n\n\n",
        " \tnaïve 日本 🎉 ",
        "\n",
        "",
    ] {
        desktop.xclip("primary", "UTF8_STRING", text.as_bytes());
        assert_eq!(x11.selection().unwrap(), text);
    }
    let long = "0123456789äöü\n".repeat(200_000);
    desktop.xclip("primary", "UTF8_STRING", long.as_bytes());
    assert!(x11.selection().unwrap() == long);
}

#[test]
fn reads_latin1_selections() {
    let desktop = desktop!();
    own_selection(&desktop, "PRIMARY", &["STRING"], |_| {
        Reply::Data(b"caf\xe9\n".to_vec())
    });
    assert_eq!(desktop.x11().selection().unwrap(), "café\n");
}

#[test]
fn a_selection_without_text_is_empty() {
    let desktop = desktop!();
    own_selection(&desktop, "PRIMARY", &["image/png"], |_| Reply::Never);
    assert_eq!(desktop.x11().selection().unwrap(), "");
}

#[test]
fn gives_up_on_a_selection_owner_that_never_answers() {
    let desktop = desktop!();
    own_selection(&desktop, "PRIMARY", &["UTF8_STRING"], |_| Reply::Never);
    let start = Instant::now();
    let error = format!("{:#}", desktop.x11().selection().unwrap_err());
    assert!(error.contains("didn't answer"), "{error}");
    let seconds = start.elapsed().as_secs_f32();
    assert!((1.9..4.0).contains(&seconds), "{seconds}");
}

#[test]
fn restores_every_clipboard_format() {
    let desktop = desktop!();
    let x11 = desktop.x11();
    assert_eq!(x11.clipboard().unwrap(), []);
    assert_eq!(x11.clipboard_text().unwrap(), None);

    let content = vec![
        item("text/html", "<b>fett</b>"),
        item("UTF8_STRING", "fett ü\n"),
        item("STRING", b"fett \xfc\n"),
        item("TEXT", "fett ü\n"),
        item("image/png", (0..=255).collect::<Vec<u8>>()),
        item("x-special/gnome-copied-files", "copy\nfile:///tmp/a%20b"),
        item("application/x-empty", ""),
        item("application/x-large", noise(3 << 20)),
    ];
    x11.set_clipboard(&content).unwrap();
    assert!(x11.clipboard().unwrap() == content);
    assert_eq!(x11.clipboard_text().unwrap().unwrap(), "fett ü\n");

    x11.set_clipboard_text("").unwrap();
    assert_eq!(x11.clipboard_text().unwrap().unwrap(), "");

    x11.set_clipboard(&Vec::new()).unwrap();
    assert_eq!(x11.clipboard().unwrap(), []);
    wait_for("the helpers to exit", || desktop.helpers().is_empty());
}

#[test]
fn restores_data_larger_than_a_request() {
    let desktop = desktop!();
    let x11 = desktop.x11();
    let content = vec![item(
        "image/png",
        noise(x11.conn.maximum_request_bytes() + 5),
    )];
    x11.set_clipboard(&content).unwrap();
    assert!(x11.clipboard().unwrap() == content);
}

#[test]
fn one_bad_format_does_not_lose_the_others() {
    let desktop = desktop!();
    let targets = &[
        "TARGETS",
        "SAVE_TARGETS",
        "text/hangs",
        "UTF8_STRING",
        "text/x-rest",
    ];
    own_selection(&desktop, "CLIPBOARD", targets, |target| match target {
        "text/hangs" => Reply::Never,
        _ => Reply::Data(target.into()),
    });
    let expected = [
        item("UTF8_STRING", "UTF8_STRING"),
        item("text/x-rest", "text/x-rest"),
    ];
    assert_eq!(desktop.x11().clipboard().unwrap(), expected);
}

#[test]
fn an_unreadable_clipboard_is_an_error_not_empty() {
    let desktop = desktop!();
    own_selection(&desktop, "CLIPBOARD", &["UTF8_STRING"], |_| Reply::Never);
    let error = format!("{:#}", desktop.x11().clipboard().unwrap_err());
    assert!(error.contains("couldn't save the clipboard"), "{error}");
}

#[test]
fn does_not_have_an_image_converted_to_every_format() {
    let desktop = desktop!();
    let targets = &[
        "image/bmp",
        "image/tiff",
        "image/jpeg",
        "image/x-icon",
        "image/webp",
        "image/avif",
        "image/png",
        "text/html",
    ];
    let requests = own_selection(&desktop, "CLIPBOARD", targets, |target| match target {
        "text/html" => Reply::Data(target.into()),
        _ => Reply::Slow(Duration::from_millis(700), 1000),
    });
    let start = Instant::now();
    let content = desktop.x11().clipboard().unwrap();
    assert!(start.elapsed() < Duration::from_secs(4));
    let formats: Vec<_> = content.iter().map(|item| item.format.as_str()).collect();
    assert!(formats.contains(&"image/png") && formats.contains(&"text/html"));
    assert!(requests.try_iter().count() <= 5);
}

#[test]
fn skips_formats_over_the_size_limit() {
    let desktop = desktop!();
    let targets = &["text/huge", "UTF8_STRING"];
    own_selection(&desktop, "CLIPBOARD", targets, |target| match target {
        "text/huge" => Reply::Incr(65 << 20),
        _ => Reply::Data(target.into()),
    });
    let start = Instant::now();
    let content = desktop.x11().clipboard().unwrap();
    assert_eq!(content, [item("UTF8_STRING", "UTF8_STRING")]);
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn xclip_reads_our_clipboard() {
    let desktop = desktop!("xclip");
    let x11 = desktop.x11();
    let paste = |target| desktop.output("xclip", &["-o", "-selection", "clipboard", "-t", target]);
    let text = "naïve €\n\n";
    x11.set_clipboard_text(text).unwrap();
    for target in [
        "UTF8_STRING",
        "TEXT",
        "text/plain",
        "text/plain;charset=utf-8",
    ] {
        assert_eq!(String::from_utf8(paste(target)).unwrap(), text, "{target}");
    }
    assert_eq!(paste("STRING"), b"na\xefve ?\n\n");
    let targets = String::from_utf8(paste("TARGETS")).unwrap();
    for target in ["TARGETS", "TIMESTAMP", "MULTIPLE", "UTF8_STRING", "STRING"] {
        assert!(targets.lines().any(|line| line == target), "{targets}");
    }
    assert_eq!(paste("image/png"), b"");

    let image = noise(3 << 20);
    x11.set_clipboard(&vec![item("image/png", image.clone())])
        .unwrap();
    assert!(paste("image/png") == image);
}

#[test]
fn reads_what_xclip_copied() {
    let desktop = desktop!("xclip");
    let x11 = desktop.x11();
    desktop.xclip("clipboard", "UTF8_STRING", "naïve\n\n".as_bytes());
    assert_eq!(x11.clipboard_text().unwrap().unwrap(), "naïve\n\n");

    let image = noise(3 << 20);
    desktop.xclip("clipboard", "image/png", &image);
    assert!(x11.clipboard().unwrap() == [item("image/png", image)]);
}

#[test]
fn answers_timestamp_and_multiple() {
    let desktop = desktop!();
    let x11 = desktop.x11();
    let large = noise(1 << 20);
    let content = vec![
        item("UTF8_STRING", "small"),
        item("image/png", large.clone()),
    ];
    x11.set_clipboard(&content).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let clipboard = x11.atoms.CLIPBOARD;
    let time = x11
        .convert(clipboard, x11.atoms.TIMESTAMP, deadline, 100)
        .unwrap()
        .unwrap();
    assert_eq!(time.format, 32);
    assert_ne!(time.data, [0; 4]);

    let conn = &x11.conn;
    let atom = |name: &str| {
        let cookie = conn.intern_atom(false, name.as_bytes()).unwrap();
        cookie.reply().unwrap().atom
    };
    let window = create_window(conn, x11.root).unwrap();
    let [list, a, b, c] = ["LIST", "A", "B", "C"].map(atom);
    let (utf8, png) = (x11.atoms.UTF8_STRING, atom("image/png"));
    let pairs = [utf8, a, atom("no/such-format"), b, png, c];
    conn.change_property32(PropMode::REPLACE, window, list, atom("ATOM_PAIR"), &pairs)
        .unwrap();
    conn.convert_selection(window, clipboard, x11.atoms.MULTIPLE, list, CURRENT_TIME)
        .unwrap();
    let mut answered = false;
    let mut received = Vec::new();
    let read = |delete, property| {
        conn.get_property(delete, window, property, AtomEnum::ANY, 0, 1 << 20)
            .unwrap()
            .reply()
            .unwrap()
    };
    while let Some(event) = next_event(conn, deadline).unwrap() {
        match event {
            Event::SelectionNotify(event) => {
                assert_eq!(event.property, list);
                assert_eq!(read(false, a).value, b"small");
                let pairs: Vec<u32> = read(false, list).value32().unwrap().collect();
                assert_eq!(pairs, [utf8, a, NONE, NONE, png, c]);
                assert_eq!(read(true, c).type_, x11.atoms.INCR);
                answered = true;
            }
            Event::PropertyNotify(event)
                if answered && event.atom == c && event.state == Property::NEW_VALUE =>
            {
                let chunk = read(true, c).value;
                if chunk.is_empty() {
                    break;
                }
                received.extend(chunk);
            }
            _ => {}
        }
    }
    assert!(received == large);
}

/// Ask for a large image, and return once the first chunk is there.
fn start_transfer(x11: &X11) -> xproto::Window {
    let window = create_window(&x11.conn, x11.root).unwrap();
    let png = x11.conn.intern_atom(false, b"image/png").unwrap();
    let png = png.reply().unwrap().atom;
    let property = x11.atoms.BETTRWRITE_DATA;
    x11.conn
        .convert_selection(window, x11.atoms.CLIPBOARD, png, property, CURRENT_TIME)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match next_event(&x11.conn, deadline).unwrap().unwrap() {
            Event::SelectionNotify(event) => {
                assert_eq!(event.property, property);
                x11.conn.delete_property(window, property).unwrap();
                x11.conn.sync().unwrap();
                return window;
            }
            _ => continue,
        }
    }
}

#[test]
fn survives_requestors_that_vanish() {
    let desktop = desktop!();
    let x11 = desktop.x11();
    let content = vec![item("image/png", noise(2 << 20))];
    x11.set_clipboard(&content).unwrap();

    let window = start_transfer(&x11);
    x11.conn.destroy_window(window).unwrap();
    let other = desktop.x11();
    start_transfer(&other);
    drop(other);
    // Never fetches the rest, but keeps its window
    start_transfer(&x11);

    assert!(x11.clipboard().unwrap() == content);
}

#[test]
fn the_old_content_can_be_fetched_to_the_end_after_a_new_copy() {
    let desktop = desktop!();
    let old = desktop.x11();
    let image = noise(2 << 20);
    old.set_clipboard(&vec![item("image/png", image.clone())])
        .unwrap();
    let window = start_transfer(&old);
    desktop.x11().set_clipboard_text("new").unwrap();

    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let property = old.atoms.BETTRWRITE_DATA;
        let chunk = old
            .conn
            .get_property(true, window, property, AtomEnum::ANY, 0, 1 << 20)
            .unwrap()
            .reply()
            .unwrap();
        if chunk.type_ != NONE && chunk.value.is_empty() {
            break;
        }
        received.extend(chunk.value);
        assert!(Instant::now() < deadline);
    }
    assert!(received == image);
    wait_for("the old helper to exit", || desktop.helpers().len() == 1);
}

#[test]
fn the_helper_is_independent_of_us() {
    let desktop = desktop!("xclip");
    let lock_file = desktop.home.path().join("lock");
    let lock = File::create(&lock_file).unwrap();
    lock.lock().unwrap();
    desktop.x11().set_clipboard_text("text").unwrap();
    drop(lock);
    File::open(&lock_file).unwrap().try_lock().unwrap();

    let [pid] = desktop.helpers()[..] else {
        panic!("not one helper");
    };
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let session = stat.rsplit(')').next().unwrap().split_whitespace().nth(3);
    assert_eq!(session, Some(pid.to_string().as_str()));
    for fd in 0..3 {
        let target = fs::read_link(format!("/proc/{pid}/fd/{fd}")).unwrap();
        assert!(target.to_string_lossy().starts_with("pipe:"), "{target:?}");
    }

    desktop.xclip("clipboard", "UTF8_STRING", b"something else");
    // Also gone from the process table, so not a zombie
    wait_for("the helper to exit", || {
        !PathBuf::from(format!("/proc/{pid}")).exists()
    });
}

#[test]
#[ignore = "run by the_clipboard_outlives_us_and_the_terminal"]
fn set_clipboard_from_a_terminal() {
    if let Ok(display) = std::env::var("BETTRWRITE_TEST_DISPLAY") {
        let x11 = X11::connect(Some(&display)).unwrap();
        x11.set_clipboard_text("from a terminal").unwrap();
    }
}

#[test]
fn the_clipboard_outlives_us_and_the_terminal() {
    let desktop = desktop!("script");
    let test = "platform::x11::tests::set_clipboard_from_a_terminal";
    let program = std::env::current_exe().unwrap();
    let shell_command = format!("'{}' --ignored --exact {test}; sleep 60", program.display());
    let mut terminal = desktop
        .command("script")
        .args(["-q", "-c", &shell_command, "/dev/null"])
        .env("BETTRWRITE_TEST_DISPLAY", &desktop.display)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let x11 = desktop.x11();
    let has_text = || x11.clipboard_text().unwrap().as_deref() == Some("from a terminal");
    wait_for("the clipboard", has_text);
    terminal.kill().unwrap();
    terminal.wait().unwrap();
    thread::sleep(Duration::from_millis(500));
    assert!(has_text());
}

/// A running `listen`, reporting the commands of the pressed hotkeys and the problems.
struct Listener {
    presses: Receiver<String>,
    problems: Receiver<(String, String)>,
    thread: JoinHandle<Result<()>>,
}

impl Listener {
    fn start(desktop: &Desktop, keys: &[&str]) -> Self {
        let (press_sender, presses) = channel();
        let (problem_sender, problems) = channel();
        let hotkeys: Vec<_> = keys
            .iter()
            .chain(&["super+f12"])
            .map(|keys| Hotkey {
                keys: keys.to_string(),
                command: vec!["run".into(), keys.to_string()],
            })
            .collect();
        let display = desktop.display.clone();
        let thread = thread::spawn(move || {
            hotkeys::listen(
                Some(&display),
                &hotkeys,
                &mut |hotkey, reason| {
                    let _ = problem_sender.send((hotkey.keys.clone(), reason.into()));
                },
                &mut |hotkey| {
                    let _ = press_sender.send(hotkey.command[1].clone());
                },
            )
        });
        let listener = Self {
            presses,
            problems,
            thread,
        };
        wait_for("the listener", || {
            desktop.xdotool(&["key", "super+F12"]);
            !listener.pressed().is_empty()
        });
        listener
    }

    fn pressed(&self) -> Vec<String> {
        thread::sleep(Duration::from_millis(300));
        self.presses.try_iter().collect()
    }
}

#[test]
fn hotkeys_fire_once_per_press() {
    let desktop = desktop!("xdotool");
    let keys = ["ctrl+alt+e", "Super+Shift+Space", "ctrl+f5", "ctrl+?"];
    let listener = Listener::start(&desktop, &keys);
    assert_eq!(listener.problems.try_iter().count(), 0);

    desktop.xdotool(&["key", "ctrl+alt+e"]);
    assert_eq!(listener.pressed(), ["ctrl+alt+e"]);
    desktop.xdotool(&["key", "super+shift+space", "ctrl+F5", "ctrl+shift+slash"]);
    assert_eq!(listener.pressed(), keys[1..]);
    desktop.xdotool(&["key", "ctrl+e", "alt+e", "e", "ctrl+alt+shift+e", "F5"]);
    assert_eq!(listener.pressed(), [""; 0]);

    // With each combination of the locks
    for lock in ["Num_Lock", "Caps_Lock", "Num_Lock"] {
        desktop.xdotool(&["key", lock]);
        desktop.xdotool(&["key", "ctrl+alt+e"]);
        assert_eq!(listener.pressed(), ["ctrl+alt+e"], "{lock}");
    }
    desktop.xdotool(&["key", "ctrl+alt+e", "ctrl+alt+e", "ctrl+alt+e"]);
    assert_eq!(listener.pressed(), ["ctrl+alt+e"; 3]);
}

#[test]
fn holding_a_hotkey_fires_once() {
    let desktop = desktop!("xdotool");
    let listener = Listener::start(&desktop, &["ctrl+alt+e"]);

    // To be sure that this X server repeats keys, watch another one without any filtering
    let (conn, root) = connect(Some(&desktop.display)).unwrap();
    let (f9, _) = keyboard::Keyboard::load(&conn)
        .unwrap()
        .find(0xffc6)
        .unwrap();
    conn.grab_key(
        false,
        root,
        ModMask::ANY,
        f9,
        GrabMode::ASYNC,
        GrabMode::ASYNC,
    )
    .unwrap()
    .check()
    .unwrap();
    desktop.xdotool(&["keydown", "F9", "sleep", "1.5", "keyup", "F9"]);
    let mut presses = 0;
    while let Some(event) = conn.poll_for_event().unwrap() {
        presses += usize::from(matches!(event, Event::KeyPress(_)));
    }
    assert!(presses > 5, "{presses}");

    desktop.xdotool(&["keydown", "ctrl", "keydown", "alt", "keydown", "e"]);
    desktop.xdotool(&["sleep", "1.5"]);
    desktop.xdotool(&["keyup", "e", "keyup", "alt", "keyup", "ctrl"]);
    assert_eq!(listener.pressed(), ["ctrl+alt+e"]);
    desktop.xdotool(&["key", "ctrl+alt+e"]);
    assert_eq!(listener.pressed(), ["ctrl+alt+e"]);
}

#[test]
fn reports_unavailable_hotkeys_and_keeps_the_others() {
    let desktop = desktop!("xdotool");
    let (conn, root) = connect(Some(&desktop.display)).unwrap();
    let keyboard = keyboard::Keyboard::load(&conn).unwrap();
    let (e, _) = keyboard.find('e'.into()).unwrap();
    // Only with Num Lock on, which would make ours work half the time
    let modifiers = ModMask::CONTROL | ModMask::M1 | ModMask::M2;
    conn.grab_key(false, root, modifiers, e, GrabMode::ASYNC, GrabMode::ASYNC)
        .unwrap()
        .check()
        .unwrap();

    let keys = [
        "ctrl+alt+e",
        "ctrl+alt+s",
        "Alt+Control+S",
        "ctrl+banana",
        "ctrl+я",
    ];
    let listener = Listener::start(&desktop, &keys);
    let problems: Vec<_> = listener.problems.iter().take(4).collect();
    let expected = [
        ("Alt+Control+S", "already used for `run ctrl+alt+s`"),
        ("ctrl+banana", "unknown key `banana`"),
        ("ctrl+я", "the current keyboard layout has no such key"),
        // It got some time to become free
        ("ctrl+alt+e", "another program already uses it"),
    ];
    assert_eq!(
        problems,
        expected.map(|(keys, reason)| (keys.to_owned(), reason.to_owned()))
    );
    desktop.xdotool(&["key", "ctrl+alt+e", "ctrl+alt+s"]);
    assert_eq!(listener.pressed(), ["ctrl+alt+s"]);
}

#[test]
fn waits_for_another_program_to_release_a_hotkey() {
    let desktop = desktop!("xdotool");
    let take_e = || {
        let (conn, root) = connect(Some(&desktop.display)).unwrap();
        let (e, _) = keyboard::Keyboard::load(&conn)
            .unwrap()
            .find('e'.into())
            .unwrap();
        conn.grab_key(
            false,
            root,
            ModMask::ANY,
            e,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )
        .unwrap()
        .check()
        .unwrap();
        conn
    };

    let other = take_e();
    let listener = Listener::start(&desktop, &["ctrl+alt+e", "ctrl+alt+s"]);
    // The free one works already
    desktop.xdotool(&["key", "ctrl+alt+e", "ctrl+alt+s"]);
    assert_eq!(listener.pressed(), ["ctrl+alt+s"]);
    drop(other);
    thread::sleep(Duration::from_millis(500));
    desktop.xdotool(&["key", "ctrl+alt+e"]);
    assert_eq!(listener.pressed(), ["ctrl+alt+e"]);
    thread::sleep(Duration::from_secs(2));
    assert_eq!(listener.problems.try_iter().count(), 0);
}

#[test]
fn checking_hotkeys_is_patient_too() {
    let desktop = desktop!();
    let (conn, root) = connect(Some(&desktop.display)).unwrap();
    let keyboard = keyboard::Keyboard::load(&conn).unwrap();
    let take = |letter: char| {
        let (key, _) = keyboard.find(letter.into()).unwrap();
        conn.grab_key(
            false,
            root,
            ModMask::ANY,
            key,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )
        .unwrap()
        .check()
        .unwrap();
        key
    };
    let e = take('e');
    take('s');
    let hotkeys = ["ctrl+alt+e", "ctrl+alt+s", "ctrl+alt+x"].map(|keys| Hotkey {
        keys: keys.into(),
        command: Vec::new(),
    });
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(700));
            conn.ungrab_key(e, root, ModMask::ANY)
                .unwrap()
                .check()
                .unwrap();
        });
        let problems = hotkeys::check(Some(&desktop.display), &hotkeys).unwrap();
        let taken = "another program already uses it";
        assert_eq!(problems, [("ctrl+alt+s".to_owned(), taken.to_owned())]);
    });
    // They are free for the daemon now
    let start = Instant::now();
    assert_eq!(
        hotkeys::check(Some(&desktop.display), &hotkeys[2..]).unwrap(),
        []
    );
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn hotkeys_follow_the_keyboard_layout() {
    let desktop = desktop!("xdotool", "setxkbmap");
    let listener = Listener::start(&desktop, &["ctrl+alt+a"]);
    // The key labelled A on French keyboards is Q on others
    let (q, a) = ("24", "38");
    desktop.xdotool(&["key", &format!("ctrl+alt+{a}")]);
    assert_eq!(listener.pressed(), ["ctrl+alt+a"]);
    desktop.run("setxkbmap", &["fr"]);
    thread::sleep(Duration::from_millis(500));
    desktop.xdotool(&["key", &format!("ctrl+alt+{a}")]);
    assert_eq!(listener.pressed(), [""; 0]);
    desktop.xdotool(&["key", &format!("ctrl+alt+{q}")]);
    assert_eq!(listener.pressed(), ["ctrl+alt+a"]);

    desktop.run("setxkbmap", &["us,ru", "-option", "grp:menu_toggle"]);
    thread::sleep(Duration::from_millis(500));
    let x11 = desktop.x11();
    tap(&x11, &[NEXT_LAYOUT]);
    assert_eq!(active_group(&x11), 1);
    let (control, alt) = (0xffe3, 0xffe9);
    tap(&x11, &[control, alt, 'a'.into()]);
    assert_eq!(listener.pressed(), ["ctrl+alt+a"]);
}

#[test]
fn listening_ends_with_the_x_server() {
    let mut desktop = desktop!("xdotool");
    let listener = Listener::start(&desktop, &["ctrl+alt+e"]);
    desktop.server.kill().unwrap();
    let error = listener.thread.join().unwrap().unwrap_err();
    assert!(format!("{error:#}").contains("lost the X server"));
}

/// Press these keys together. Unlike xdotool, this leaves the active layout alone.
fn tap(x11: &X11, keysyms: &[u32]) {
    let keyboard = keyboard::Keyboard::load(&x11.conn).unwrap();
    let keys: Vec<_> = keysyms
        .iter()
        .map(|&k| keyboard.find(k).unwrap().0)
        .collect();
    let presses = keys.iter().map(|&key| (KEY_PRESS_EVENT, key));
    let releases = keys.iter().rev().map(|&key| (KEY_RELEASE_EVENT, key));
    for (event, key) in presses.chain(releases) {
        x11.conn
            .xtest_fake_input(event, key, CURRENT_TIME, NONE, 0, 0, 0)
            .unwrap()
            .check()
            .unwrap();
    }
}

fn active_group(x11: &X11) -> u16 {
    let state = x11.conn.query_pointer(x11.root).unwrap().reply().unwrap();
    u16::from(state.mask) >> 13
}

/// Give a window of ours the focus, and return the keys pressed and released in it as
/// (pressed, keysym, modifiers).
fn record_keys(desktop: &Desktop, action: impl FnOnce(&X11)) -> Vec<(bool, u32, u16)> {
    let (conn, root) = connect(Some(&desktop.display)).unwrap();
    let window = conn.generate_id().unwrap();
    let events = EventMask::KEY_PRESS | EventMask::KEY_RELEASE;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        root,
        0,
        0,
        100,
        100,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::new()
            .event_mask(events)
            .override_redirect(1),
    )
    .unwrap();
    conn.map_window(window).unwrap();
    conn.set_input_focus(InputFocus::PARENT, window, CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    action(&desktop.x11());
    conn.sync().unwrap();
    let mut keys = Vec::new();
    while let Some(event) = conn.poll_for_event().unwrap() {
        let (pressed, event) = match event {
            Event::KeyPress(event) => (true, event),
            Event::KeyRelease(event) => (false, event),
            _ => continue,
        };
        let mapping = conn.get_keyboard_mapping(event.detail, 1).unwrap();
        let keysym = mapping.reply().unwrap().keysyms[0];
        keys.push((pressed, keysym, u16::from(event.state) & 0xff));
    }
    let down = conn.query_keymap().unwrap().reply().unwrap().keys;
    assert_eq!(down, [0; 32], "keys left pressed");
    keys
}

#[test]
fn presses_the_right_keys() {
    let desktop = desktop!();
    let (shift, control) = (0xffe1, 0xffe3);
    let v = u32::from('v');
    let keys = record_keys(&desktop, |x11| x11.paste(PasteKeys::Normal).unwrap());
    assert_eq!(
        keys,
        [
            (true, control, 0),
            (true, v, 4),
            (false, v, 4),
            (false, control, 4)
        ]
    );
    let keys = record_keys(&desktop, |x11| x11.paste(PasteKeys::Terminal).unwrap());
    assert_eq!(
        keys,
        [
            (true, control, 0),
            (true, shift, 4),
            (true, v, 5),
            (false, v, 5),
            (false, shift, 5),
            (false, control, 4)
        ]
    );
    let keys = record_keys(&desktop, |x11| x11.select_back(3).unwrap());
    let left = 0xff51;
    let presses: Vec<_> = keys.iter().filter(|(pressed, ..)| *pressed).collect();
    assert_eq!(
        presses,
        [
            &(true, shift, 0),
            &(true, left, 1),
            &(true, left, 1),
            &(true, left, 1)
        ]
    );
    let keys = record_keys(&desktop, |x11| x11.deselect().unwrap());
    assert_eq!(keys, [(true, 0xff53, 0), (false, 0xff53, 0)]);
}

#[test]
fn waits_until_all_keys_are_released() {
    let desktop = desktop!("xdotool");
    let x11 = desktop.x11();
    x11.wait_for_keys().unwrap();

    // The modifiers first, then the hotkey's own key
    desktop.xdotool(&["keydown", "ctrl", "keydown", "alt", "keydown", "e"]);
    thread::scope(|scope| {
        scope.spawn(|| {
            desktop.xdotool(&["sleep", "0.4", "keyup", "ctrl", "keyup", "alt"]);
            desktop.xdotool(&["sleep", "0.4", "keyup", "e"]);
        });
        let start = Instant::now();
        x11.wait_for_keys().unwrap();
        assert!(start.elapsed() > Duration::from_millis(700));
    });

    desktop.xdotool(&["keydown", "super"]);
    let start = Instant::now();
    let error = format!("{:#}", x11.wait_for_keys().unwrap_err());
    assert!(error.contains("still being held"), "{error}");
    let seconds = start.elapsed().as_secs_f32();
    assert!((2.9..5.0).contains(&seconds), "{seconds}");
    desktop.xdotool(&["keyup", "super"]);
}

#[test]
fn a_selection_belongs_to_the_app_it_was_made_in() {
    let mut desktop = gtk_desktop!();
    let first = desktop.open_app("first", "text", "0");
    desktop.xdotool(&["key", "ctrl+a"]);
    let second = desktop.open_app("second", "other", "0");
    let x11 = desktop.x11();
    wait_for("the selection", || x11.selection().unwrap() == "text");
    assert!(x11.selection_belongs_to(&first).unwrap());
    assert!(!x11.selection_belongs_to(&second).unwrap());

    // Same text, but taken over by a program without windows
    desktop.xclip("primary", "UTF8_STRING", b"text");
    assert!(x11.selection_belongs_to(&first).unwrap());
    assert!(x11.selection_belongs_to(&second).unwrap());
}

#[test]
fn a_program_can_use_several_connections() {
    let mut desktop = gtk_desktop!();
    let other = desktop.open_app("other", "other", "0");
    // Connections of the test itself: one owns the selection, the other has the window
    own_selection(&desktop, "PRIMARY", &["UTF8_STRING"], |_| {
        Reply::Data(b"text".into())
    });
    let x11 = desktop.x11();
    let window = map_window(&x11, x11.root, "Test");
    let window = Window {
        id: window.to_string(),
        class: "Test".into(),
    };
    wait_for("the window manager", || {
        let list = x11.atoms._NET_CLIENT_LIST;
        let list = x11
            .conn
            .get_property(false, x11.root, list, AtomEnum::WINDOW, 0, 100);
        let list = list.unwrap().reply().unwrap();
        list.value32().unwrap().any(|w| w.to_string() == window.id)
    });
    assert!(x11.selection_belongs_to(&window).unwrap());
    assert!(!x11.selection_belongs_to(&other).unwrap());
}

#[test]
fn selecting_again_gives_a_new_id() {
    let mut desktop = gtk_desktop!();
    let x11 = desktop.x11();
    assert_eq!(x11.selection_id().unwrap(), None);
    desktop.open_app("app", "text", "0");
    let select = || {
        desktop.xdotool(&["key", "Right", "ctrl+a"]);
        thread::sleep(Duration::from_millis(300));
        assert_eq!(x11.selection().unwrap(), "text");
        x11.selection_id().unwrap().unwrap()
    };
    let first = select();
    assert_eq!(x11.selection_id().unwrap().unwrap(), first);
    assert_ne!(select(), first);

    // It has no timestamps
    desktop.xclip("primary", "UTF8_STRING", b"text");
    assert_eq!(x11.selection_id().unwrap(), None);
    own_selection(&desktop, "PRIMARY", &["TIMESTAMP"], |_| Reply::Never);
    let start = Instant::now();
    assert_eq!(x11.selection_id().unwrap(), None);
    assert!(start.elapsed() < Duration::from_millis(1500));
}

/// Watch the input during `action`.
fn touched(x11: &X11, action: impl FnOnce()) -> bool {
    let hotkeys = [Hotkey {
        keys: "ctrl+alt+e".into(),
        command: Vec::new(),
    }];
    let watch = x11.watch_input(&hotkeys).unwrap();
    action();
    watch.touched().unwrap()
}

#[test]
fn notices_input_that_can_change_the_selection() {
    let mut desktop = gtk_desktop!();
    let listener = Listener::start(&desktop, &["ctrl+alt+e"]);
    let app = desktop.open_app("app", "text", "0");
    let x11 = desktop.x11();
    let key = |keys: &'static str| || desktop.xdotool(&["key", keys]);

    assert!(!touched(&x11, || {}));
    assert!(touched(&x11, key("x")));
    assert!(touched(&x11, key("Left")));
    assert!(touched(&x11, key("alt+Tab")));
    assert!(touched(&x11, key("ctrl+e")));
    assert!(touched(&x11, || desktop.click(&app, "300", "1")));
    assert!(touched(&x11, || desktop.click(&app, "300", "2")));

    for button in ["4", "5", "6", "7"] {
        assert!(!touched(&x11, || desktop.click(&app, "50", button)));
    }
    assert!(!touched(&x11, key("shift")));
    assert!(!touched(&x11, key("Num_Lock")));
    assert!(!touched(&x11, key("XF86AudioRaiseVolume")));
    // Our own hotkey, now with Num Lock on. It reaches the listener, not the app.
    listener.pressed();
    assert!(!touched(&x11, key("ctrl+alt+e")));
    assert_eq!(listener.pressed(), ["ctrl+alt+e"]);

    // Input doesn't go to the app while something has the keyboard, but may do anything
    let (conn, root) = connect(Some(&desktop.display)).unwrap();
    conn.grab_keyboard(false, root, CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)
        .unwrap()
        .reply()
        .unwrap();
    assert!(touched(&x11, key("x")));
}

#[test]
fn keys_held_before_the_watch_began_do_not_count() {
    let mut desktop = gtk_desktop!();
    desktop.open_app("app", "", "0");
    let x11 = desktop.x11();
    desktop.xdotool(&["keydown", "a"]);
    assert!(!touched(&x11, || thread::sleep(Duration::from_millis(
        1200
    ))));
    assert!(!touched(&x11, || desktop.xdotool(&["keyup", "a"])));
    assert!(touched(&x11, || desktop.xdotool(&["key", "a"])));
    assert!(
        desktop.editor_text().len() > 5,
        "the X server didn't repeat"
    );
}

#[test]
fn input_into_our_own_windows_does_not_count() {
    let mut desktop = gtk_desktop!();
    let app = desktop.open_app("app", "text", "0");
    let x11 = desktop.x11();
    let watch = x11.watch_input(&[]).unwrap();
    let ours = desktop.open_app("bettrwrite", "menu", "0");
    desktop.xdotool(&["key", "x"]);
    desktop.click(&ours, "50", "1");
    assert!(!watch.touched().unwrap());
    // Also in a watch that starts while it is open
    assert!(!touched(&x11, || desktop.xdotool(&["key", "x"])));
    // The key that closes it, although it is gone by the time we ask
    desktop.xdotool(&["key", "Escape"]);
    wait_for("the app", || {
        x11.active_window().unwrap() == Some(app.clone())
    });
    assert!(!watch.touched().unwrap());
    desktop.xdotool(&["key", "x"]);
    assert!(watch.touched().unwrap());
}

#[test]
fn a_key_that_closes_our_window_does_not_count() {
    let mut desktop = gtk_desktop!();
    desktop.open_app("app", "text", "0");
    let x11 = desktop.x11();
    let ours = map_window(&x11, x11.root, "bettrwrite");
    let is_active = || x11.active_window_id().unwrap() == Some(ours);
    wait_for("our window", is_active);
    let watch = desktop.x11().watch_input(&[]).unwrap();
    // Nobody else can ask the X server anything until the window is gone
    x11.conn.grab_server().unwrap();
    tap(&x11, &['x'.into()]);
    x11.conn.destroy_window(ours).unwrap();
    x11.conn.ungrab_server().unwrap().check().unwrap();
    assert!(!watch.touched().unwrap());
}

#[test]
fn tells_our_windows_apart_without_a_window_manager() {
    let desktop = desktop!("xdotool");
    let x11 = desktop.x11();
    let ours = map_window(&x11, x11.root, "bettrwrite");
    let focus = |window: u32| {
        x11.conn
            .set_input_focus(InputFocus::PARENT, window, CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
    };
    focus(ours);
    assert!(!touched(&x11, || desktop.xdotool(&["key", "x"])));
    desktop.xdotool(&["mousemove", "5", "5"]);
    assert!(!touched(&x11, || desktop.xdotool(&["click", "1"])));
    let other = map_window(&x11, x11.root, "Other");
    focus(other);
    assert!(touched(&x11, || desktop.xdotool(&["key", "x"])));
    assert!(touched(&x11, || desktop.xdotool(&["click", "1"])));
}

#[test]
fn misses_no_press_right_before_the_question() {
    let desktop = desktop!();
    let x11 = desktop.x11();
    let other = desktop.x11();
    for _ in 0..200 {
        let watch = x11.watch_input(&[]).unwrap();
        assert!(!watch.touched().unwrap());
        tap(&other, &['x'.into()]);
        assert!(watch.touched().unwrap());
    }
}

#[test]
fn keys_we_press_ourselves_do_not_count() {
    let desktop = desktop!("xdotool");
    let x11 = desktop.x11();
    let watch = x11.watch_input(&[]).unwrap();
    x11.select_back(3).unwrap();
    x11.deselect().unwrap();
    x11.paste(PasteKeys::Normal).unwrap();
    assert!(!watch.touched().unwrap());
    desktop.xdotool(&["key", "x"]);
    assert!(watch.touched().unwrap());
    assert!(touched(&x11, || desktop.x11().deselect().unwrap()));
}

const LONG: Duration = Duration::from_secs(10);

#[test]
fn tells_when_a_slow_app_has_fetched_the_text() {
    let mut desktop = gtk_desktop!();
    let app = desktop.open_app("app", "", "1.5");
    let x11 = desktop.x11();
    // More than fits into one message, but not many lines, which take GTK long to lay out
    let line = "naïve text ".repeat(9) + "\n";
    let text = line.repeat(4_000);
    let offer = x11.offer_text(&text, Some(&app)).unwrap();
    // As a clipboard manager would
    desktop.output("xclip", &["-o", "-selection", "clipboard"]);
    let start = Instant::now();
    x11.paste(PasteKeys::Normal).unwrap();
    assert!(offer.was_fetched(LONG).unwrap());
    assert!(start.elapsed() > Duration::from_millis(1400));
    x11.set_clipboard_text("what was there before").unwrap();
    // Again, without waiting
    assert!(offer.was_fetched(Duration::ZERO).unwrap());
    // The app may still be busy inserting this much text, or too busy to answer
    wait_for("the pasted text", || {
        thread::sleep(Duration::from_millis(1000));
        desktop.xdotool(&["key", "ctrl+a"]);
        x11.selection().is_ok_and(|selected| selected == text)
    });
}

#[test]
fn only_the_app_counts_as_fetching_the_text() {
    let mut desktop = gtk_desktop!();
    let other = desktop.open_app("other", "", "0");
    let app = desktop.open_app("app", "", "0");
    let x11 = desktop.x11();
    let second = Duration::from_secs(1);
    let offer = x11.offer_text("text", Some(&app)).unwrap();
    let offer_to_any = x11.offer_text("text", None).unwrap();
    // The second offer replaced the first, so nobody will fetch that one
    let start = Instant::now();
    assert!(!offer.was_fetched(LONG).unwrap());
    assert!(start.elapsed() < second);

    desktop.output("xclip", &["-o", "-selection", "clipboard"]);
    let start = Instant::now();
    assert!(!offer_to_any.was_fetched(second).unwrap());
    assert!(start.elapsed() >= second);

    let offer = x11.offer_text("text", Some(&app)).unwrap();
    assert_eq!(x11.clipboard_text().unwrap().unwrap(), "text");
    x11.activate(&other).unwrap();
    x11.paste(PasteKeys::Normal).unwrap();
    assert!(!offer.was_fetched(second).unwrap());
    x11.activate(&app).unwrap();
    x11.paste(PasteKeys::Normal).unwrap();
    assert!(offer.was_fetched(LONG).unwrap());

    let offer = x11.offer_text("text", None).unwrap();
    x11.paste(PasteKeys::Normal).unwrap();
    assert!(offer.was_fetched(LONG).unwrap());
    // The text is still there when nobody listens to the helper any more
    drop(offer);
    for _ in 0..3 {
        assert_eq!(x11.clipboard_text().unwrap().unwrap(), "text");
    }
}

#[test]
fn fetching_the_text_before_the_paste_does_not_count() {
    let desktop = desktop!();
    let x11 = desktop.x11();
    // This test is the app here
    let window = Window {
        id: map_window(&x11, x11.root, "Test").to_string(),
        class: "Test".into(),
    };
    let offer = x11.offer_text("text", Some(&window)).unwrap();
    let fetch = || assert_eq!(x11.clipboard_text().unwrap().unwrap(), "text");
    fetch();
    thread::sleep(Duration::from_millis(300));
    x11.paste(PasteKeys::Normal).unwrap();
    assert!(!offer.was_fetched(Duration::from_millis(500)).unwrap());
    fetch();
    assert!(offer.was_fetched(LONG).unwrap());
}

/// Create and show a window with this class.
fn map_window(x11: &X11, parent: u32, class: &str) -> u32 {
    let window = x11.conn.generate_id().unwrap();
    x11.conn
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            parent,
            0,
            0,
            10,
            10,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )
        .unwrap();
    if !class.is_empty() {
        let class = format!("instance\0{class}\0");
        x11.conn
            .change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                class.as_bytes(),
            )
            .unwrap();
    }
    x11.conn.map_window(window).unwrap().check().unwrap();
    window
}

#[test]
fn finds_the_focused_window_without_a_window_manager() {
    let desktop = desktop!("xdotool");
    let x11 = desktop.x11();
    assert_eq!(x11.active_window().unwrap(), None);

    let focus = |window: u32| {
        x11.conn
            .set_input_focus(InputFocus::PARENT, window, CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
    };
    let top = map_window(&x11, x11.root, "Class");
    let child = map_window(&x11, top, "");
    let window = Window {
        id: top.to_string(),
        class: "Class".into(),
    };
    focus(child);
    assert_eq!(x11.active_window().unwrap(), Some(window.clone()));

    // The focus follows the pointer
    for pointer_root in [InputFocus::POINTER_ROOT.into(), x11.root] {
        focus(pointer_root);
        desktop.xdotool(&["mousemove", "5", "5"]);
        assert_eq!(x11.active_window().unwrap(), Some(window.clone()));
        desktop.xdotool(&["mousemove", "500", "500"]);
        assert_eq!(x11.active_window().unwrap(), None);
    }

    x11.activate(&window).unwrap();
    assert_eq!(x11.active_window().unwrap(), Some(window));
}

#[test]
fn switches_between_windows() {
    let mut desktop = desktop!("dbus-run-session", "xfwm4", "zenity", "xdotool");
    desktop.start_window_manager();
    let first = desktop.open_editor("first", "one");
    let second = desktop.open_editor("second", "two");
    assert_eq!(first.class.to_lowercase(), "zenity");
    assert_ne!(first.id, second.id);

    let x11 = desktop.x11();
    x11.activate(&first).unwrap();
    assert_eq!(x11.active_window().unwrap(), Some(first.clone()));
    assert_eq!(desktop.editor_text(), "one");
    x11.activate(&second).unwrap();
    assert_eq!(desktop.editor_text(), "two");

    desktop.run("xdotool", &["windowclose", &first.id]);
    wait_for("the window to close", || x11.activate(&first).is_err());
    let error = x11.activate(&first).unwrap_err().to_string();
    assert!(error.contains("closed"), "{error}");
}

#[test]
fn pastes_into_a_gtk_window() {
    let mut desktop = desktop!(
        "dbus-run-session",
        "xfwm4",
        "zenity",
        "xdotool",
        "setxkbmap"
    );
    desktop.start_window_manager();
    desktop.open_editor("editor", "teh text");
    let x11 = desktop.x11();

    let layout = |args: &[&str]| {
        desktop.run("setxkbmap", args);
        thread::sleep(Duration::from_millis(500));
    };
    let paste = |text: &str| {
        x11.set_clipboard_text(text).unwrap();
        x11.paste(PasteKeys::Normal).unwrap();
        // The editor reads the clipboard a little later
        thread::sleep(Duration::from_millis(500));
    };

    desktop.xdotool(&["key", "ctrl+a"]);
    paste("the text\nnaïve 日本\n");
    assert_eq!(desktop.editor_text(), "the text\nnaïve 日本\n");

    // That left everything selected, so each paste replaces the last
    desktop.xdotool(&["key", "Caps_Lock", "Num_Lock"]);
    paste("with locks");
    desktop.xdotool(&["key", "Caps_Lock", "Num_Lock"]);
    assert_eq!(desktop.editor_text(), "with locks");

    layout(&["us,ru", "-option", "grp:menu_toggle"]);
    tap(&x11, &[NEXT_LAYOUT]);
    paste("second layout");
    assert_eq!(active_group(&x11), 1);
    layout(&["us"]);
    assert_eq!(desktop.editor_text(), "second layout");

    // The first paste adds a key for the V, the second reuses it
    layout(&["ru"]);
    let keyboard = || keyboard::Keyboard::load(&x11.conn).unwrap();
    assert!(keyboard().find('v'.into()).is_none());
    paste("no Latin ");
    let added = keyboard();
    paste("layout");
    assert!(keyboard() == added);
    layout(&["us"]);
    assert_eq!(desktop.editor_text(), "no Latin layout");
}

#[test]
fn selects_the_pasted_text() {
    let mut desktop = desktop!("dbus-run-session", "xfwm4", "zenity", "xdotool");
    desktop.start_window_manager();
    desktop.open_editor("editor", "ab");
    let x11 = desktop.x11();
    desktop.xdotool(&["key", "ctrl+End"]);
    x11.set_clipboard_text("cdé日").unwrap();
    x11.paste(PasteKeys::Normal).unwrap();
    thread::sleep(Duration::from_millis(500));
    x11.select_back(3).unwrap();
    wait_for("the selection", || x11.selection().unwrap() == "dé日");
}
