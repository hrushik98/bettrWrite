use std::process::Child;

use serde_json::json;

use super::*;

fn item(format: &str, data: &[u8]) -> ClipboardItem {
    ClipboardItem {
        format: format.into(),
        data: data.into(),
    }
}

#[test]
fn picks_the_most_useful_format() {
    let pick = |formats: &[&'static str]| most_useful(formats.iter().copied());
    assert_eq!(pick(&[]), None);
    assert_eq!(pick(&["text/html", TEXT, "STRING"]), Some(TEXT));
    assert_eq!(pick(&["text/html", "image/bmp"]), Some("image/bmp"));
    assert_eq!(pick(&["image/bmp", "image/png"]), Some("image/png"));
    // Cells copied from a spreadsheet
    assert_eq!(pick(&["image/png", "text/html", TEXT]), Some(TEXT));
    assert_eq!(
        pick(&[TEXT, "text/uri-list", "x-special/gnome-copied-files"]),
        Some("x-special/gnome-copied-files")
    );
    assert_eq!(pick(&["application/x-thing"]), Some("application/x-thing"));
}

#[test]
fn ydotool_arguments() {
    let args = |keys: &[&str], count, old| {
        let (key, modifiers) = keys.split_last().unwrap();
        ydotool_args(modifiers, key, count, old).join(" ")
    };
    assert_eq!(
        args(&["ctrl", "shift", "V"], 1, false),
        "key --key-delay=5 29:1 42:1 47:1 47:0 29:0 42:0"
    );
    assert_eq!(
        args(&["shift", "Left"], 2, false),
        "key --key-delay=5 42:1 105:1 105:0 105:1 105:0 42:0"
    );
    assert_eq!(
        args(&["shift", "Left"], 2, true),
        "key --delay 302 shift+Left shift+Left"
    );
}

#[test]
fn finds_the_focused_sway_window() {
    let tree = |focused: Value| {
        json!({"id": 1, "focused": false, "nodes": [
            {"id": 2, "focused": false, "nodes": [], "floating_nodes": [focused]},
            {"id": 3, "focused": false, "pid": 7, "app_id": "other"},
        ]})
    };
    let window = |id: &str, class: &str| {
        Some(Window {
            id: id.into(),
            class: class.into(),
        })
    };
    let native = json!({"id": 9, "focused": true, "pid": 5, "app_id": "foot"});
    assert_eq!(sway_window(&tree(native)), window("9", "foot"));
    let x11 = json!({"id": 9, "focused": true, "pid": 5, "app_id": null,
        "window_properties": {"class": "XTerm"}});
    assert_eq!(sway_window(&tree(x11)), window("9", "XTerm"));
    let workspace = json!({"id": 9, "focused": true, "nodes": []});
    assert_eq!(sway_window(&tree(workspace)), None);
}

#[test]
fn reads_the_hyprland_window() {
    let window = hyprland_window(&json!({"address": "0x55d0c", "class": "kitty"})).unwrap();
    assert_eq!((&*window.id, &*window.class), ("0x55d0c", "kitty"));
    assert_eq!(hyprland_window(&json!({})), None);
}

#[test]
fn hanging_and_missing_tools() {
    assert!(run("no-such-tool", &[""; 0], &[], 1).unwrap().is_none());
    let error = run("sleep", &["60"], &[], 1).err().unwrap();
    assert_eq!(error.to_string(), "sleep didn't respond");
}

/// Runs `inside_sway` in a Sway session without a screen.
#[test]
fn works_on_sway() {
    let tools = ["sway", "swaymsg", "wl-copy", "wtype", "zenity"];
    let installed = |tool: &str| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path).any(|dir| dir.join(tool).exists())
    };
    if let Some(tool) = tools.into_iter().find(|tool| !installed(tool)) {
        assert!(!is_set("CI"), "{tool} is missing");
        eprintln!("skipped, {tool} is missing");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let [config, script, log] = ["config", "script", "log"].map(|name| dir.path().join(name));
    let config_text = format!("xwayland disable\nexec sh '{}'\n", script.display());
    std::fs::write(&config, config_text).unwrap();
    let script_text = format!(
        "'{}' --exact platform::wayland::tests::inside_sway --ignored --nocapture > '{}' 2>&1\n\
         swaymsg exit\n",
        std::env::current_exe().unwrap().display(),
        log.display()
    );
    std::fs::write(&script, script_text).unwrap();
    let mut sway = Command::new("timeout");
    sway.args(["60", "sway", "--config"])
        .arg(&config)
        .env("XDG_RUNTIME_DIR", dir.path())
        .env("WLR_BACKENDS", "headless")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .env("WLR_RENDERER", "pixman")
        .env("GDK_BACKEND", "wayland")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("SWAYSOCK")
        .env_remove("DBUS_SESSION_BUS_ADDRESS");
    let output = sway.output().unwrap();
    let log = std::fs::read_to_string(log).unwrap_or_default();
    assert!(
        log.contains("test result: ok. 1 passed"),
        "{log}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn entry(text: &str) -> Killed {
    let entry = Command::new("zenity")
        .args(["--entry", "--entry-text", text])
        .stdout(Stdio::piped())
        .spawn();
    Killed(entry.unwrap())
}

fn wait_for_window(wayland: &Wayland, other_than: Option<&Window>) -> Window {
    for _ in 0..100 {
        if let Some(window) = wayland.active_window().unwrap()
            && Some(&window) != other_than
        {
            // Active isn't yet ready for keys
            sleep(Duration::from_millis(500));
            return window;
        }
        sleep(Duration::from_millis(100));
    }
    panic!("no window appeared");
}

#[test]
#[ignore = "run by works_on_sway"]
fn inside_sway() {
    // Apps set the selection only on a seat with a keyboard, and there is no real one
    let _keyboard = Killed(Command::new("wtype").args(["-s", "60000"]).spawn().unwrap());
    let wayland = Wayland::new().unwrap();

    assert_eq!(wayland.selection().unwrap(), "");
    assert_eq!(wayland.clipboard().unwrap(), []);
    assert_eq!(wayland.clipboard_text().unwrap(), None);
    assert_eq!(wayland.active_window().unwrap(), None);

    let text = " héllo\n\n";
    wl_copy(&["--primary", "--type", TEXT], text.as_bytes()).unwrap();
    assert_eq!(wayland.selection().unwrap(), text);

    wayland.set_clipboard_text(text).unwrap();
    assert_eq!(wayland.clipboard_text().unwrap().unwrap(), text);

    let html = item("text/html", b"<b>x</b>");
    let plain = item(TEXT, b"x\n");
    let image = item("image/png", &[0, 159, 10, 0, 10].repeat(100_000));
    wayland.set_clipboard(&vec![html, plain.clone()]).unwrap();
    assert_eq!(wayland.clipboard().unwrap(), [plain]);
    wayland.set_clipboard(&vec![image.clone()]).unwrap();
    assert_eq!(wayland.clipboard().unwrap(), [image]);
    assert_eq!(wayland.clipboard_text().unwrap(), None);
    wayland.set_clipboard(&Vec::new()).unwrap();
    assert_eq!(wayland.clipboard().unwrap(), []);

    let mut first = entry("old text");
    let first_window = wait_for_window(&wayland, None);
    assert!(first_window.class.contains("zenity"), "{first_window:?}");
    let second = entry("");
    wait_for_window(&wayland, Some(&first_window));
    wayland.activate(&first_window).unwrap();
    drop(second);

    // The entry starts with its text selected
    wayland.set_clipboard_text("new text").unwrap();
    wayland.paste(PasteKeys::Normal).unwrap();
    sleep(Duration::from_millis(300));
    wayland.select_back(4).unwrap();
    // This also shows whether the right text was selected. The selection itself doesn't: GTK 4
    // offers an empty one if text in a single-line field was selected with Shift and arrow keys.
    wayland.set_clipboard_text("word").unwrap();
    wayland.paste(PasteKeys::Normal).unwrap();
    sleep(Duration::from_millis(300));
    wayland.press(&["ctrl"], "a", 1).unwrap();
    sleep(Duration::from_millis(300));
    assert_eq!(wayland.selection().unwrap(), "new word");
    wayland.press(&[], "Return", 1).unwrap();
    let mut answer = String::new();
    let mut stdout = first.0.stdout.take().unwrap();
    stdout.read_to_string(&mut answer).unwrap();
    assert_eq!(answer, "new word\n");
}
