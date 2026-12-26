use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::{Child, Stdio};
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::config::{Action, load_from, render};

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
      "model": "deepseek-flash", "prompt": "Old prompt",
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
        home,
        runtime_dir: Some(dir.path().join("run")),
        program: "/opt/my apps/bettrwrite".into(),
        env: no_env,
        check_hotkeys: |_| Ok(Vec::new()),
    };
    (dir, context)
}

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
    let (_dir, ctx) = context();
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

/// A process that looks like xbindkeys for this home folder. SIGHUP makes it create a file.
struct FakeXbindkeys(Child);

impl FakeXbindkeys {
    fn start(dir: &Path, home: &Path, args: &[&str]) -> Self {
        let program = dir.join("xbindkeys");
        if !program.exists() {
            symlink("/bin/bash", &program).unwrap();
        }
        let script = "trap 'touch \"$HOME/reloaded\"' HUP; touch \"$HOME/ready\"; \
            while :; do read -rt 0.05 <> <(:); done";
        let child = Command::new(program)
            .args(["-c", script, "x"])
            .args(args)
            .env("HOME", home)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let fake = Self(child);
        wait_for(|| home.join("ready").exists());
        fs::remove_file(home.join("ready")).unwrap();
        fake
    }

    fn is_running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for FakeXbindkeys {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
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

    xbindkeys::retire(&ctx.home).unwrap();
    assert!(!ours.is_running());
    assert!(other_user.is_running() && other_file.is_running());
    assert!(!autostart.exists());
    assert_eq!(fs::read_to_string(&rc).unwrap(), "\n");
    assert_eq!(mode_of(&rc), 0o640);
    let backup = ctx.home.join(".xbindkeysrc.bettrwrite-backup");
    assert_eq!(fs::read_to_string(&backup).unwrap(), text);

    // Nothing to do the second time, and a later backup doesn't replace the first
    assert!(xbindkeys::retire(&ctx.home).unwrap().is_empty());
    write(&rc, &format!("# new\n{text}"));
    xbindkeys::retire(&ctx.home).unwrap();
    assert_eq!(fs::read_to_string(&backup).unwrap(), text);
    assert!(ctx.home.join(".xbindkeysrc.bettrwrite-backup-2").exists());
}

#[test]
fn xbindkeys_reloads_when_others_are_left() {
    let (dir, ctx) = context();
    let mut running = FakeXbindkeys::start(dir.path(), &ctx.home, &[]);
    let rc = ctx.home.join(".xbindkeysrc");
    write(
        &rc,
        &format!("{}\"xterm\"\n  F1\n", old_bindings(&ctx.home)),
    );
    let autostart = ctx.home.join(".config/autostart/xbindkeys.desktop");
    write(&autostart, OUR_AUTOSTART);

    xbindkeys::retire(&ctx.home).unwrap();
    wait_for(|| ctx.home.join("reloaded").exists());
    assert!(running.is_running());
    assert!(autostart.exists());

    // Someone else's autostart entry stays even without bindings
    write(&rc, &old_bindings(&ctx.home));
    write(&autostart, "[Desktop Entry]\nExec=xbindkeys\n");
    xbindkeys::retire(&ctx.home).unwrap();
    assert!(!running.is_running());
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
    // `daemon` comes first, as for the real one. As a test name it matches nothing
    command
        .args([
            "daemon",
            "setup::tests::fake_daemon",
            "--exact",
            "--ignored",
        ])
        .env("FAKE_DAEMON_LOCK", lock);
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
    write(&rc, &old_bindings(&ctx.home));
    let autostart = ctx.home.join(".config/autostart/xbindkeys.desktop");
    write(&autostart, OUR_AUTOSTART);
    uninstall_with(&ctx, true, true).unwrap();
    assert!(!ctx.config_dir().exists());

    assert_eq!(fs::read_to_string(&rc).unwrap(), old_bindings(&ctx.home));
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
