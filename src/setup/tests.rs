use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::{Child, Stdio};
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::config::{Action, load_from, render};
use xbindkeys::retire;

const OLD_CONFIG: &str = r#"{
  "settings": {
    "openai_api_key": "YOUR_OPENAI_API_KEY_OR_NULL",
    "deepseek_api_key": "sk-old",
    "ollama_base_url": "192.168.1.5:11434"
  },
  "shortcuts": [
    { "id": "summarize_short", "keys": "control + shift + s", "backend": "ollama",
      "model": "mistral:latest", "prompt": "Summarize", "ollama_options": { "temperature": 0.6 } },
    { "id": "grammar_correct", "keys": "control + e", "backend": "deepseek",
      "model": "deepseek-flash", "prompt": "You are a helpful assistant that corrects grammar and spelling errors in the provided text without changing its meaning or tone. Only fix errors - don't rewrite the text. Output ONLY the corrected text.",
      "ollama_options": { "temperature": 0.3 }, "openai_options": { "temperature": 0.3 },
      "deepseek_options": { "temperature": 0.3, "thinking": { "type": "enabled" }, "reasoning_effort": "low" } },
    { "id": "translate", "keys": "alt + F5", "backend": "deepseek", "model": "deepseek-flash",
      "prompt": "To Spanish", "deepseek_options": { "temperature": 1.3, "stop": null } },
    { "id": "casual", "keys": "m:0x4 + c:39", "backend": "deepseek", "model": "deepseek-flash",
      "prompt": "Casual", "deepseek_options": { "temperature": 1.3 } },
    { "id": "clash", "keys": "Control+Alt + E", "backend": "openai", "model": "gpt-4o",
      "prompt": "Clash", "openai_options": { "temperature": 0.3 } },
    { "id": "broken", "keys": "control + b", "backend": "skynet", "prompt": "x" }
  ]
}"#;

fn no_env(_: &str) -> Option<String> {
    None
}

/// A context in a new folder. It has no DISPLAY, so setup never starts a daemon.
fn context() -> (TempDir, Context) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(home.join(".config")).unwrap();
    fs::create_dir(dir.path().join("run")).unwrap();
    let context = Context {
        config_home: home.join(".config"),
        state_home: home.join(".local/state"),
        home,
        runtime_dir: Some(dir.path().join("run")),
        program: "/opt/my apps/bettrwrite".into(),
        env: no_env,
        check_hotkeys: |_| Ok(Vec::new()),
    };
    (dir, context)
}

/// Like `context`, but with a desktop where the daemon starts.
fn desktop_context() -> (TempDir, Context) {
    let (dir, mut ctx) = context();
    ctx.env = |name| (name == "DISPLAY").then(|| ":none".into());
    // Setup runs `<program> daemon` in the home folder, so with a shell as the program this script
    // is the daemon. Writing a program here instead can fail while another test starts a process.
    ctx.program = ctx.home.join("sh");
    symlink("/bin/sh", &ctx.program).unwrap();
    let lock = ctx.lock_file().unwrap();
    fs::create_dir(lock.parent().unwrap()).unwrap();
    let script = format!(
        "FAKE_DAEMON_LOCK='{}' exec '{}' {}",
        lock.display(),
        std::env::current_exe().unwrap().display(),
        FAKE_DAEMON.join(" "),
    );
    fs::write(ctx.home.join("daemon"), script).unwrap();
    (dir, ctx)
}

/// `daemon` comes first, as for the real one. As a test name it matches nothing.
const FAKE_DAEMON: [&str; 4] = [
    "daemon",
    "setup::tests::fake_daemon",
    "--exact",
    "--ignored",
];

fn setup_with(ctx: &Context, args: SetupArgs, key: Option<&str>) -> Result<()> {
    let prompt = Prompt { interactive: false };
    run_setup(ctx, &args, key.map(Into::into), &prompt)
}

fn uninstall_with(ctx: &Context, purge: bool, yes: bool) -> Result<()> {
    let prompt = Prompt { interactive: false };
    run_uninstall(ctx, &UninstallArgs { purge, yes }, &prompt)
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn action<'a>(config: &'a Config, id: &str) -> &'a Action {
    config.actions.iter().find(|a| a.id == id).unwrap()
}

/// The lines that the old installer appended.
fn old_bindings(home: &Path) -> String {
    format!(
        "\n# bettrWrite Shortcuts (Managed by installer)\n\
         \"{0}/.config/bettrwrite/bettrwrite.sh grammar_correct\"\n  control + e\n\
         \"~/.config/bettrwrite/bettrwrite.sh summarize_short\"\n  control + shift + s\n",
        home.display()
    )
}

#[test]
fn first_setup() {
    let (_dir, ctx) = context();
    setup_with(&ctx, SetupArgs::default(), Some("sk-new")).unwrap();

    let file = ctx.config_file();
    let mut expected = config::defaults();
    expected.providers.get_mut("deepseek").unwrap().api_key = Some("sk-new".into());
    assert_eq!(load_from(&file).unwrap(), expected);
    assert_eq!(fs::read_to_string(&file).unwrap(), render(&expected));
    assert_eq!(mode_of(&file), 0o600);
    assert_eq!(mode_of(&ctx.config_dir()), 0o700);

    let entry = fs::read_to_string(ctx.autostart_file()).unwrap();
    assert!(entry.contains("\nExec=\"/opt/my apps/bettrwrite\" daemon\n"));
    assert!(!ctx.home.join(".xbindkeysrc").exists());
}

#[test]
fn second_setup_keeps_the_users_changes() {
    let (_dir, ctx) = context();
    let file = ctx.config_file();
    setup_with(&ctx, SetupArgs::default(), Some("sk-one")).unwrap();
    let edited = fs::read_to_string(&file)
        .unwrap()
        .replace("dictionary = []", "dictionary = [\"Hrushik\"] # me")
        .replace("ctrl+alt+z", "ctrl+alt+u")
        .replace("id = \"formal\"", "id = \"posh\"");
    fs::write(&file, &edited).unwrap();

    setup_with(&ctx, SetupArgs::default(), None).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), edited);

    let args = SetupArgs {
        provider: Some("openai".into()),
        model: Some("gpt-4o".into()),
        ..Default::default()
    };
    setup_with(&ctx, args, Some("sk-two")).unwrap();
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("dictionary = [\"Hrushik\"] # me"));
    let config = load_from(&file).unwrap();
    assert_eq!(config.general.provider, "openai");
    assert_eq!(config.hotkeys.undo.as_deref(), Some("ctrl+alt+u"));
    action(&config, "posh");
    let key = |name: &str| config.providers[name].api_key.as_deref();
    assert_eq!(
        (key("deepseek"), key("openai")),
        (Some("sk-one"), Some("sk-two"))
    );
    assert_eq!(config.providers["openai"].model, "gpt-4o");
    assert!(config.providers["openai"].careful.is_empty());
}

#[test]
fn broken_config_is_not_overwritten() {
    let (_dir, ctx) = context();
    write(&ctx.config_file(), "[general]\nprovider = sk-secret");
    let error = setup_with(&ctx, SetupArgs::default(), None)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("line 2") && !error.contains("secret"),
        "{error}"
    );
    let text = fs::read_to_string(ctx.config_file()).unwrap();
    assert_eq!(text, "[general]\nprovider = sk-secret");
    assert!(!ctx.autostart_file().exists());
}

#[test]
fn bad_arguments_change_nothing() {
    let (_dir, ctx) = context();
    let provider = SetupArgs {
        provider: Some("skynet".into()),
        ..Default::default()
    };
    let url = SetupArgs {
        base_url: Some("localhost".into()),
        ..Default::default()
    };
    let error = setup_with(&ctx, provider, None).unwrap_err().to_string();
    assert!(error.contains("deepseek, ollama, openai"), "{error}");
    assert!(setup_with(&ctx, url, None).is_err());
    assert!(setup_with(&ctx, SetupArgs::default(), Some("")).is_err());
    let error = setup_with(&ctx, SetupArgs::default(), Some("sk secret")).unwrap_err();
    assert!(!error.to_string().contains("secret"));
    assert!(!ctx.config_dir().exists());
}

#[test]
fn key_from_the_environment_is_saved_once() {
    let (_dir, mut ctx) = context();
    ctx.env = |name| (name == "DEEPSEEK_API_KEY").then(|| "sk-env".into());
    setup_with(&ctx, SetupArgs::default(), None).unwrap();
    let file = ctx.config_file();
    let key = || {
        load_from(&file).unwrap().providers["deepseek"]
            .api_key
            .clone()
    };
    assert_eq!(key().as_deref(), Some("sk-env"));

    // Someone who takes it out wants to keep it in the environment
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace("api_key = \"sk-env\"\n", "")).unwrap();
    setup_with(&ctx, SetupArgs::default(), None).unwrap();
    assert_eq!(key(), None);
}

#[test]
fn failed_check_keeps_the_settings() {
    let (_dir, ctx) = context();
    let args = SetupArgs {
        base_url: Some("http://127.0.0.1:1".into()),
        check: true,
        ..Default::default()
    };
    let error = setup_with(&ctx, args, Some("sk-new"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("settings are saved"), "{error}");
    assert!(!error.contains("sk-new"), "{error}");
    let config = load_from(&ctx.config_file()).unwrap();
    assert_eq!(
        config.providers["deepseek"].api_key.as_deref(),
        Some("sk-new")
    );
    assert!(ctx.autostart_file().exists());
}

#[test]
fn wayland_has_no_autostart() {
    let (_dir, mut ctx) = context();
    ctx.env = |name| (name == "WAYLAND_DISPLAY").then(|| "wayland-0".into());
    setup_with(&ctx, SetupArgs::default(), Some("sk-new")).unwrap();
    assert!(ctx.config_file().exists());
    assert!(!ctx.autostart_file().exists());
}

#[test]
fn import_from_the_shell_script_version() {
    let (_dir, ctx) = desktop_context();
    let old = ctx.old_config_dir().join("config.json");
    write(&old, OLD_CONFIG);
    let before = "\"xterm\"\n  control+shift + q\n";
    let after = "\"firefox # 1\"\n  Mod4 + f\n# end";
    let rc = ctx.home.join(".xbindkeysrc");
    write(&rc, &format!("{before}{}{after}", old_bindings(&ctx.home)));
    setup_with(&ctx, SetupArgs::default(), None).unwrap();

    assert_eq!(fs::read_to_string(&old).unwrap(), OLD_CONFIG);
    assert_eq!(
        fs::read_to_string(&rc).unwrap(),
        format!("{before}\n{after}")
    );

    let config = load_from(&ctx.config_file()).unwrap();
    assert_eq!(config.general.provider, "deepseek");
    let fix = &config::defaults().actions[0];
    assert_eq!(action(&config, "fix"), fix);
    assert!(
        config
            .actions
            .iter()
            .all(|a| a.id != "grammar_correct" && a.id != "broken")
    );

    let deepseek = &config.providers["deepseek"];
    assert_eq!(deepseek.api_key.as_deref(), Some("sk-old"));
    assert_eq!(
        deepseek.careful,
        config::defaults().providers["deepseek"].careful
    );
    assert_eq!(config.providers["openai"].api_key, None);

    let summarize = action(&config, "summarize_short");
    assert_eq!(summarize.name, "Summarize short");
    assert_eq!(summarize.prompt, "Summarize");
    assert_eq!(summarize.hotkey.as_deref(), Some("ctrl+shift+s"));
    let provider = &config.providers[summarize.provider.as_ref().unwrap()];
    assert_eq!(provider.kind, ProviderKind::Ollama);
    assert_eq!(provider.model, "mistral:latest");
    assert_eq!(provider.base_url, "http://192.168.1.5:11434");
    assert_eq!(provider.careful, toml::toml! { temperature = 0.6 });

    // Same id as a built-in action, and options of its own
    let translate = action(&config, "translate_2");
    assert_eq!(translate.hotkey.as_deref(), Some("alt+f5"));
    let copy = translate.provider.as_ref().unwrap();
    assert_eq!(copy, "deepseek_translate");
    assert_eq!(config.providers[copy].api_key.as_deref(), Some("sk-old"));
    assert_eq!(
        config.providers[copy].careful,
        toml::toml! { temperature = 1.3 }
    );
    let casual = action(&config, "casual");
    assert_eq!(
        (&casual.provider, &casual.hotkey),
        (&translate.provider, &None)
    );

    let clash = action(&config, "clash");
    assert_eq!(
        (clash.provider.as_deref(), &clash.hotkey),
        (Some("openai"), &None)
    );
    assert_eq!(config.providers["openai"].model, "gpt-4o");
    assert_eq!(
        config.providers["openai"].careful,
        toml::toml! { temperature = 0.3 }
    );

    // A new key also reaches the copy, and the old file isn't imported again
    setup_with(&ctx, SetupArgs::default(), Some("sk-new")).unwrap();
    let again = load_from(&ctx.config_file()).unwrap();
    assert_eq!(again.actions, config.actions);
    assert_eq!(
        again.providers["deepseek_translate"].api_key.as_deref(),
        Some("sk-new")
    );
    process::stop_daemon(&ctx.lock_file().unwrap()).unwrap();
}

#[test]
fn broken_old_config_stops_setup() {
    let (_dir, ctx) = context();
    write(
        &ctx.old_config_dir().join("config.json"),
        "{\"key\": \"sk-secret\",\n oops",
    );
    let error = format!(
        "{:#}",
        setup_with(&ctx, SetupArgs::default(), None).unwrap_err()
    );
    assert!(
        error.contains("config.json") && error.contains("line 2"),
        "{error}"
    );
    assert!(!error.contains("secret"), "{error}");
    assert!(!ctx.config_file().exists());
}

#[test]
fn hotkeys_are_translated() {
    for (old, new) in [
        ("control + shift + s", Some("ctrl+shift+s")),
        ("Shift+Mod1 +Control+ T", Some("ctrl+alt+shift+t")),
        ("Mod4 + space", Some("super+space")),
        ("F9", Some("f9")),
        ("Control + b:1", None),
        ("release+control + a", None),
        ("control", None),
        ("a + b", None),
        ("", None),
    ] {
        assert_eq!(import::hotkey(old).as_deref(), new, "{old}");
    }
}

#[test]
fn only_our_bindings_are_removed() {
    let home = Path::new("/home/me");
    let ours = "\"/home/me/.config/bettrwrite/bettrwrite.sh a\"\n  control + e\n";
    let check = |before: &str, after: &str, removed: usize, left: usize| {
        let result = xbindkeys::without_ours(before.as_bytes(), home);
        assert_eq!(String::from_utf8(result.text).unwrap(), after);
        assert_eq!((result.removed, result.left), (removed, left), "{before}");
    };
    check(ours, "", 1, 0);
    check(ours.trim_end(), "", 1, 0);
    check("\"$HOME/.config/bettrwrite/bettrwrite.sh\"\n a", "", 1, 0);
    for kept in [
        "\"/home/other/.config/bettrwrite/bettrwrite.sh a\"\n  F1\n",
        "\"/home/me/.config/bettrwrite/bettrwrite.sh.old a\"\n  F1\n",
        "\"vim ~/.config/bettrwrite/bettrwrite.sh\"\n  F1\n",
        "\"xterm\"\r\n  F1\r\n",
    ] {
        check(
            &format!("{kept}{ours}{kept}"),
            &format!("{kept}{kept}"),
            1,
            2,
        );
    }
    // Comments and lines without a command do nothing in xbindkeys, but stay
    let inert = "# \"/home/me/.config/bettrwrite/bettrwrite.sh a\"\n  control + e\n\nkeystate_numlock = enable\n";
    check(&format!("{inert}{ours}"), inert, 1, 0);
    // A command without a key line must not take the next binding with it
    let next = "\"xterm\"\n  F1\n";
    check(
        &format!("{}\n{next}", ours.lines().next().unwrap()),
        next,
        1,
        1,
    );

    let invalid = b"\"xterm \xff\"\n  F1\n";
    let result = xbindkeys::without_ours(invalid, home);
    assert_eq!(result.text, invalid);
}

const OUR_AUTOSTART: &str = "[Desktop Entry]\nType=Application\nName=XBindKeys\n\
    Comment=Starts xbindkeys for custom keyboard shortcuts (used by bettrWrite)\nExec=xbindkeys\n";

/// A process that looks like xbindkeys for this home folder.
struct FakeXbindkeys {
    child: Child,
    home: PathBuf,
}

impl FakeXbindkeys {
    fn start(dir: &Path, home: &Path, args: &[&str]) -> Self {
        let program = dir.join("xbindkeys");
        if !program.exists() {
            symlink("/bin/bash", &program).unwrap();
        }
        // Waits without starting other processes, which would look like xbindkeys too for a moment
        let script = "cd; [ -p pipe ] || mkfifo pipe; exec 3<>pipe; : >ready; read <&3";
        let child = Command::new(program)
            .args(["-c", script, "x"])
            .args(args)
            .env("HOME", home)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let fake = Self {
            child,
            home: home.to_owned(),
        };
        wait_for(|| home.join("ready").exists());
        fs::remove_file(home.join("ready")).unwrap();
        fake
    }

    fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
}

impl Drop for FakeXbindkeys {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Setup may have started it again
        for process in process::xbindkeys(&self.home) {
            let _ = process.stop();
        }
    }
}

fn wait_for(condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(10), "timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn xbindkeys_stops_when_nothing_is_left() {
    let (dir, ctx) = context();
    let other_home = dir.path().join("other");
    fs::create_dir(&other_home).unwrap();
    let mut ours = FakeXbindkeys::start(dir.path(), &ctx.home, &[]);
    let mut other_user = FakeXbindkeys::start(dir.path(), &other_home, &[]);
    let mut other_file = FakeXbindkeys::start(dir.path(), &ctx.home, &["-f", "/other"]);
    let rc = ctx.home.join(".xbindkeysrc");
    let text = old_bindings(&ctx.home);
    write(&rc, &text);
    fs::set_permissions(&rc, fs::Permissions::from_mode(0o640)).unwrap();
    let autostart = ctx.home.join(".config/autostart/xbindkeys.desktop");
    write(&autostart, OUR_AUTOSTART);

    retire(&ctx.home).unwrap();
    assert!(!ours.is_running());
    assert!(other_user.is_running() && other_file.is_running());
    assert!(!autostart.exists());
    assert_eq!(fs::read_to_string(&rc).unwrap(), "\n");
    assert_eq!(mode_of(&rc), 0o640);
    let backup = ctx.home.join(".xbindkeysrc.bettrwrite-backup");
    assert_eq!(fs::read_to_string(&backup).unwrap(), text);

    // Nothing to do the second time, and a later backup doesn't replace the first
    assert!(retire(&ctx.home).unwrap().done.is_empty());
    write(&rc, &format!("# new\n{text}"));
    retire(&ctx.home).unwrap();
    assert_eq!(fs::read_to_string(&backup).unwrap(), text);
    assert!(ctx.home.join(".xbindkeysrc.bettrwrite-backup-2").exists());
}

#[test]
fn xbindkeys_restarts_when_others_are_left() {
    let (dir, ctx) = context();
    let mut running = FakeXbindkeys::start(dir.path(), &ctx.home, &[]);
    let rc = ctx.home.join(".xbindkeysrc");
    write(
        &rc,
        &format!("{}\"xterm\"\n  F1\n", old_bindings(&ctx.home)),
    );
    let autostart = ctx.home.join(".config/autostart/xbindkeys.desktop");
    write(&autostart, OUR_AUTOSTART);

    retire(&ctx.home).unwrap();
    wait_for(|| ctx.home.join("ready").exists());
    assert!(!running.is_running());
    assert!(autostart.exists());

    // Someone else's autostart entry stays even without bindings
    write(&rc, &old_bindings(&ctx.home));
    write(&autostart, "[Desktop Entry]\nExec=xbindkeys\n");
    retire(&ctx.home).unwrap();
    assert!(process::xbindkeys(&ctx.home).is_empty());
    assert!(autostart.exists());
}

/// Not a test: the process that the daemon tests start, from this same program.
#[test]
#[ignore]
fn fake_daemon() {
    let Some(lock) = std::env::var_os("FAKE_DAEMON_LOCK") else {
        return;
    };
    let file = fs::File::create(lock).unwrap();
    if file.try_lock().is_ok() {
        std::thread::sleep(Duration::from_secs(30));
    }
}

fn fake_daemon_command(lock: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(FAKE_DAEMON).env("FAKE_DAEMON_LOCK", lock);
    command
}

#[test]
fn daemon_is_started_and_stopped() {
    let (dir, ctx) = context();
    let lock = ctx.lock_file().unwrap();
    assert!(!process::stop_daemon(&lock).unwrap());
    fs::create_dir(lock.parent().unwrap()).unwrap();
    process::start_daemon(fake_daemon_command(&lock), &lock).unwrap();
    // A second one gives up at once, because the first has the lock
    let error = process::start_daemon(fake_daemon_command(&lock), &lock).unwrap_err();
    assert!(error.to_string().contains("stopped right away"), "{error}");

    assert!(process::stop_daemon(&lock).unwrap());
    // The lock file stays, but nobody holds it
    assert!(lock.exists() && !process::stop_daemon(&lock).unwrap());

    // A program that isn't our daemon is left alone
    let mut other = Command::new("flock")
        .arg(&lock)
        .args([
            "-c",
            &format!("touch '{}/locked'; read", dir.path().display()),
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(|| dir.path().join("locked").exists());
    let error = process::stop_daemon(&lock).unwrap_err().to_string();
    assert!(error.contains("Another program"), "{error}");
    assert!(other.try_wait().unwrap().is_none());
    drop(other.stdin.take());
    other.wait().unwrap();
}

#[test]
fn uninstall_keeps_or_purges_the_settings() {
    let (_dir, ctx) = context();
    setup_with(&ctx, SetupArgs::default(), Some("sk-new")).unwrap();
    let lock = ctx.lock_file().unwrap();
    fs::create_dir(lock.parent().unwrap()).unwrap();
    process::start_daemon(fake_daemon_command(&lock), &lock).unwrap();

    // Without a terminal, --purge needs --yes
    assert!(uninstall_with(&ctx, true, false).is_err());
    assert!(ctx.autostart_file().exists());

    uninstall_with(&ctx, false, false).unwrap();
    assert!(!process::stop_daemon(&lock).unwrap());
    assert!(!ctx.autostart_file().exists());
    assert!(ctx.config_file().exists());

    write(&ctx.config_dir().join("config.json"), OLD_CONFIG);
    let other = ctx.config_dir().join("notes.txt");
    write(&other, "mine");
    uninstall_with(&ctx, true, true).unwrap();
    assert!(!ctx.config_file().exists() && !ctx.config_dir().join("config.json").exists());
    assert!(other.exists());
    fs::remove_file(other).unwrap();
    uninstall_with(&ctx, true, true).unwrap();
    setup_with(&ctx, SetupArgs::default(), Some("sk-new")).unwrap();
    let rc = ctx.home.join(".xbindkeysrc");
    write(&rc, "\"xterm\"\n  F1\n");
    let autostart = ctx.home.join(".config/autostart/xbindkeys.desktop");
    write(&autostart, OUR_AUTOSTART);
    uninstall_with(&ctx, true, true).unwrap();
    assert!(!ctx.config_dir().exists());

    assert_eq!(fs::read_to_string(&rc).unwrap(), "\"xterm\"\n  F1\n");
    assert!(autostart.exists());
}

#[test]
fn autostart_quotes_the_path() {
    let entry = desktop_entry(Path::new(r#"/a b/$x`"\%f/bettrwrite"#)).unwrap();
    let expected = r#"Exec="/a b/\\$x\\`\\"\\\\%%f/bettrwrite" daemon"#;
    assert!(entry.lines().any(|line| line == expected), "{entry}");
    assert!(desktop_entry(Path::new("/a\nb")).is_err());
}

#[test]
fn hidden_input_can_be_edited_and_cancelled() {
    let read = |mut input: &[u8]| prompt::read_hidden_line(&mut input);
    assert_eq!(read(b"wrong\x15sk-1x\x7f23\rrest").unwrap(), "sk-123");
    assert_eq!(read(b"\n").unwrap(), "");
    for cancelled in [&b"sk\x03\n"[..], b"\x04", b"sk"] {
        assert!(read(cancelled).is_err());
    }
}

fn stop_running_daemon(ctx: &Context) -> bool {
    process::stop_daemon(&ctx.lock_file().unwrap()).unwrap()
}

/// The old version as its installer left it, with xbindkeys running.
fn install_old(dir: &Path, ctx: &Context) -> (String, FakeXbindkeys) {
    let folder = ctx.old_config_dir();
    write(&folder.join("config.json"), OLD_CONFIG);
    write(&folder.join("bettrwrite.sh"), "#!/bin/bash");
    let bindings = old_bindings(&ctx.home);
    write(&ctx.home.join(".xbindkeysrc"), &bindings);
    write(&old_autostart(ctx), OUR_AUTOSTART);
    let running = FakeXbindkeys::start(dir, &ctx.home, &[]);
    (bindings, running)
}

fn old_autostart(ctx: &Context) -> PathBuf {
    ctx.home.join(".config/autostart/xbindkeys.desktop")
}

fn assert_old_is_active(ctx: &Context, bindings: &str) {
    let rc = fs::read_to_string(ctx.home.join(".xbindkeysrc")).unwrap();
    assert_eq!(rc, bindings);
    assert_eq!(
        fs::read_to_string(old_autostart(ctx)).unwrap(),
        OUR_AUTOSTART
    );
    assert_eq!(process::xbindkeys(&ctx.home).len(), 1);
    assert!(!ctx.autostart_file().exists());
    assert_eq!(xbindkeys::backups(&ctx.home), [] as [PathBuf; 0]);
}

#[test]
fn old_version_stays_until_the_new_one_runs() {
    let (dir, mut ctx) = desktop_context();
    let (bindings, mut running) = install_old(dir.path(), &ctx);
    let desktop = ctx.env;

    let no_start = SetupArgs {
        no_start: true,
        ..Default::default()
    };
    setup_with(&ctx, no_start, None).unwrap();
    assert_old_is_active(&ctx, &bindings);

    ctx.env = no_env;
    setup_with(&ctx, SetupArgs::default(), None).unwrap();
    assert_old_is_active(&ctx, &bindings);

    ctx.env = |name| (name == "WAYLAND_DISPLAY").then(|| "wayland-0".into());
    setup_with(&ctx, SetupArgs::default(), None).unwrap();
    assert_old_is_active(&ctx, &bindings);

    ctx.env = desktop;
    let runtime_dir = ctx.runtime_dir.take();
    let error = setup_with(&ctx, SetupArgs::default(), None).unwrap_err();
    assert!(error.to_string().contains("XDG_RUNTIME_DIR"), "{error}");
    assert_old_is_active(&ctx, &bindings);
    ctx.runtime_dir = runtime_dir;

    let failing_check = SetupArgs {
        base_url: Some("http://127.0.0.1:1".into()),
        check: true,
        ..Default::default()
    };
    assert!(setup_with(&ctx, failing_check, Some("sk-new")).is_err());
    assert_old_is_active(&ctx, &bindings);
    assert!(running.is_running());

    setup_with(&ctx, SetupArgs::default(), None).unwrap();
    assert!(!running.is_running());
    assert!(!old_autostart(&ctx).exists() && ctx.autostart_file().exists());
    assert!(stop_running_daemon(&ctx));
}

#[test]
fn old_version_comes_back_if_the_daemon_fails() {
    let (dir, ctx) = desktop_context();
    let (bindings, mut running) = install_old(dir.path(), &ctx);
    write(&ctx.home.join("daemon"), "exit 3");
    let error = setup_with(&ctx, SetupArgs::default(), None).unwrap_err();
    assert!(
        error.to_string().contains("Kept the old version"),
        "{error}"
    );
    // The first process was stopped, and one like it started
    assert!(!running.is_running());
    wait_for(|| ctx.home.join("ready").exists());
    assert_old_is_active(&ctx, &bindings);
    for process in process::xbindkeys(&ctx.home) {
        process.stop().unwrap();
    }

    // The same with other shortcuts
    let mixed = format!("{bindings}\"xterm\"\n  F1\n");
    write(&ctx.home.join(".xbindkeysrc"), &mixed);
    let _running = FakeXbindkeys::start(dir.path(), &ctx.home, &[]);
    setup_with(&ctx, SetupArgs::default(), None).unwrap_err();
    assert_old_is_active(&ctx, &mixed);
}

#[test]
fn failed_retirement_leaves_no_backups() {
    let (_dir, ctx) = context();
    let folder = ctx.home.join("dotfiles");
    write(&folder.join("rc"), &old_bindings(&ctx.home));
    symlink("dotfiles/rc", ctx.home.join(".xbindkeysrc")).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
    assert!(retire(&ctx.home).is_err());
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(xbindkeys::backups(&ctx.home), [] as [PathBuf; 0]);
}

/// Import a `config.json` that has only the grammar shortcut.
fn import_grammar(keys: &str, prompt: &str) -> Config {
    let shortcut = serde_json::json!({
        "id": "grammar_correct", "keys": keys, "prompt": prompt, "backend": "deepseek",
        "model": "deepseek-flash", "deepseek_options": { "temperature": 0.3 },
    });
    let json = serde_json::json!({ "settings": {}, "shortcuts": [shortcut] });
    import::import(&json.to_string()).unwrap().config
}

#[test]
fn customised_grammar_shortcut_is_kept() {
    const LAST: &str = "You are a helpful assistant that corrects grammar and spelling errors in the provided text without changing its meaning or tone. Only fix errors - don't rewrite the text. Keep line breaks and indentation exactly as they are. Output ONLY the corrected text.";
    let first = LAST.replace(" Keep line breaks and indentation exactly as they are.", "");
    let defaults = config::defaults();
    assert_eq!(
        import_grammar("control + e", LAST).actions,
        defaults.actions
    );
    assert_eq!(
        import_grammar("control + e", &first).actions,
        defaults.actions
    );

    let hotkey = |config: &Config, id: &str| action(config, id).hotkey.clone();
    let custom_keys = import_grammar("alt + g", &first);
    assert_eq!(custom_keys.actions.len(), defaults.actions.len());
    assert_eq!(hotkey(&custom_keys, "fix").as_deref(), Some("alt+g"));
    assert_eq!(
        action(&custom_keys, "fix").prompt,
        defaults.actions[0].prompt
    );
    // Can't be kept: used by another action, and a mouse button
    for keys in ["control + alt + q", "b:8"] {
        assert_eq!(import_grammar(keys, LAST).actions, defaults.actions);
    }

    let custom = import_grammar("control + e", "Correct my Telugu.");
    assert_eq!(action(&custom, "fix"), &defaults.actions[0]);
    let own = action(&custom, "grammar_correct");
    assert_eq!(own.prompt, "Correct my Telugu.");
    assert_eq!(own.hotkey.as_deref(), Some("ctrl+e"));
}

#[test]
fn import_never_pairs_a_key_with_an_unencrypted_address() {
    let import = |url: &str| {
        let settings = serde_json::json!({ "deepseek_api_key": "sk-a", "deepseek_base_url": url });
        let json = serde_json::json!({ "settings": settings, "shortcuts": [] });
        let config = import::import(&json.to_string()).unwrap().config;
        config::validate(&config, Path::new("x")).unwrap();
        config.providers["deepseek"].clone()
    };
    let (lan, local) = (import("http://192.168.1.5"), import("localhost:8080"));
    assert_eq!((&*lan.base_url, lan.api_key), ("http://192.168.1.5", None));
    assert_eq!(local.base_url, "http://localhost:8080");
    assert_eq!(local.api_key.as_deref(), Some("sk-a"));
    assert_eq!(import("ai.example.com").base_url, "https://ai.example.com");
}

#[test]
fn key_is_not_sent_to_a_new_address() {
    let (_dir, mut ctx) = context();
    setup_with(&ctx, SetupArgs::default(), Some("sk-one")).unwrap();
    let before = fs::read_to_string(ctx.config_file()).unwrap();
    let to = |url: &str| SetupArgs {
        base_url: Some(url.into()),
        ..Default::default()
    };
    let provider = |ctx: &Context| {
        let config = load_from(&ctx.config_file()).unwrap();
        config.providers["deepseek"].clone()
    };

    // The same server is fine
    setup_with(&ctx, to("https://API.deepseek.com:443/v1"), None).unwrap();
    assert_eq!(provider(&ctx).api_key.as_deref(), Some("sk-one"));
    fs::write(ctx.config_file(), &before).unwrap();

    for url in ["https://api.deepseek.com.evil.test", "http://127.0.0.1:1"] {
        let error = setup_with(&ctx, to(url), None).unwrap_err().to_string();
        assert!(error.contains("--api-key-stdin"), "{error}");
        assert_eq!(fs::read_to_string(ctx.config_file()).unwrap(), before);
    }
    let error = setup_with(&ctx, to("http://192.168.1.5/v1"), Some("sk-two")).unwrap_err();
    assert!(error.to_string().contains("unencrypted"), "{error}");
    assert_eq!(fs::read_to_string(ctx.config_file()).unwrap(), before);

    setup_with(&ctx, to("https://ai.example.test"), Some("sk-two")).unwrap();
    assert_eq!(provider(&ctx).api_key.as_deref(), Some("sk-two"));
    assert_eq!(provider(&ctx).api_key_env, None);
    // Without encryption the key is dropped, for servers that need none
    setup_with(&ctx, to("http://192.168.1.5/v1"), None).unwrap();
    assert_eq!(provider(&ctx).api_key, None);

    // A key from the environment belongs to the original address too
    ctx.env = |name| (name == "DEEPSEEK_API_KEY").then(|| "sk-env".into());
    setup_with(&ctx, to("https://ai.example.test"), None).unwrap();
    assert_eq!(
        (provider(&ctx).api_key, provider(&ctx).api_key_env),
        (None, None)
    );
    setup_with(&ctx, to("https://api.deepseek.com"), None).unwrap();
    assert_eq!(
        provider(&ctx).api_key_env.as_deref(),
        Some("DEEPSEEK_API_KEY")
    );
    assert!(setup_with(&ctx, to("https://ai.example.test"), None).is_err());
}

#[test]
fn purge_deletes_everything_of_ours() {
    let (_dir, ctx) = context();
    setup_with(&ctx, SetupArgs::default(), Some("sk-new")).unwrap();
    let runtime = ctx.runtime_dir.as_ref().unwrap().join("bettrwrite");
    let state = ctx.state_home.join("bettrwrite");
    let old_log = ctx.home.join("bettrwrite_errors.log");
    for name in ["undo.json", "last-selection", "run.lock", "daemon.lock"] {
        write(&runtime.join(name), "private");
    }
    write(&state.join("error.log"), "log");
    write(&old_log, "log");
    uninstall_with(&ctx, false, false).unwrap();
    assert!(runtime.exists() && state.exists() && old_log.exists());
    uninstall_with(&ctx, true, true).unwrap();
    assert!(!runtime.exists() && !state.exists() && !old_log.exists());
    assert!(!ctx.config_dir().exists());
    assert!(ctx.state_home.exists());
}

#[test]
fn purge_leaves_linked_files_and_names_them() {
    let (_dir, ctx) = context();
    let dotfiles = ctx.home.join("dotfiles");
    let target = dotfiles.join("config.toml");
    fs::create_dir(&dotfiles).unwrap();
    fs::create_dir(ctx.config_dir()).unwrap();
    // Setup writes to a file that a link expects, even if it isn't there yet
    symlink("../../dotfiles/config.toml", ctx.config_file()).unwrap();
    setup_with(&ctx, SetupArgs::default(), Some("sk-new")).unwrap();
    assert!(ctx.config_file().is_symlink());
    assert_eq!(mode_of(&target), 0o600);

    let found = Leftovers::find(&ctx);
    assert_eq!(found.delete, [ctx.config_file()]);
    assert_eq!(found.linked, [fs::canonicalize(&target).unwrap()]);
    uninstall_with(&ctx, true, true).unwrap();
    assert!(!ctx.config_dir().exists() && target.exists());

    // The same for a linked folder
    symlink("../dotfiles", ctx.config_dir()).unwrap();
    let found = Leftovers::find(&ctx);
    assert_eq!(found.delete, [ctx.config_dir()]);
    assert_eq!(found.linked, [fs::canonicalize(&target).unwrap()]);
    uninstall_with(&ctx, true, true).unwrap();
    assert!(!ctx.config_dir().is_symlink() && target.exists());
}

#[test]
fn purge_retires_an_old_version_first() {
    let (dir, ctx) = context();
    let (bindings, mut running) = install_old(dir.path(), &ctx);
    uninstall_with(&ctx, false, false).unwrap();
    assert_old_is_active(&ctx, &bindings);
    assert!(ctx.old_config_dir().join("bettrwrite.sh").exists());

    uninstall_with(&ctx, true, true).unwrap();
    assert!(!running.is_running());
    assert!(!ctx.old_config_dir().exists() && !old_autostart(&ctx).exists());
    assert!(!xbindkeys::has_ours(&ctx.home).unwrap());
    assert_eq!(xbindkeys::backups(&ctx.home).len(), 1);
}
