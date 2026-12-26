//! `bettrwrite setup` and `bettrwrite uninstall`.

mod import;
mod process;
mod prompt;
#[cfg(test)]
mod tests;
mod xbindkeys;

use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, IsTerminal, Read, stdin};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{Context as _, Result, bail, ensure};

use crate::config::{self, Config, Mode, ProviderKind};
use crate::engine;
use crate::platform::{self, Hotkey};
use crate::provider;
use prompt::Prompt;

#[derive(clap::Args, Default)]
pub struct SetupArgs {
    /// AI provider to use: deepseek, openai, ollama, or another one from config.toml
    #[arg(long)]
    provider: Option<String>,
    /// Model of that provider
    #[arg(long)]
    model: Option<String>,
    /// Address of that provider's API, e.g. for Ollama on another computer
    #[arg(long, value_name = "URL")]
    base_url: Option<String>,
    /// Read the API key from standard input. Arguments can be seen by other users, so there is no
    /// option that takes the key itself
    #[arg(long)]
    api_key_stdin: bool,
    /// Try the settings with a tiny request, and fail if that doesn't work
    #[arg(long)]
    check: bool,
    /// Don't start the hotkeys now, only at the next login
    #[arg(long)]
    no_start: bool,
    /// Don't ask anything: keep current settings, or use the defaults
    #[arg(long, short)]
    yes: bool,
}

#[derive(clap::Args, Default)]
pub struct UninstallArgs {
    /// Also delete the settings, including saved API keys
    #[arg(long)]
    purge: bool,
    /// Don't ask before deleting
    #[arg(long, short)]
    yes: bool,
}

/// Hotkeys that don't work, with the reason.
type Unavailable = Vec<(String, String)>;

/// Everything setup needs to know about the system, so tests can use folders of their own.
struct Context {
    home: PathBuf,
    config_home: PathBuf,
    state_home: PathBuf,
    runtime_dir: Option<PathBuf>,
    program: PathBuf,
    env: fn(&str) -> Option<String>,
    check_hotkeys: fn(&[Hotkey]) -> Result<Unavailable>,
}

impl Context {
    fn detect() -> Result<Self> {
        ensure!(
            !rustix::process::getuid().is_root(),
            "Run this as your normal user, without sudo"
        );
        let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let home = config::home_dir()?;
        let state_home = env("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        Ok(Self {
            state_home: state_home.unwrap_or_else(|| home.join(".local/state")),
            home,
            config_home: config::xdg_config_home()?,
            runtime_dir: env("XDG_RUNTIME_DIR").map(PathBuf::from),
            program: std::env::current_exe().context("Can't find the bettrwrite program")?,
            env,
            check_hotkeys: platform::check_hotkeys,
        })
    }

    fn config_dir(&self) -> PathBuf {
        self.config_home.join("bettrwrite")
    }

    fn config_file(&self) -> PathBuf {
        self.config_dir().join("config.toml")
    }

    /// The shell script version ignored `XDG_CONFIG_HOME`.
    fn old_config_dir(&self) -> PathBuf {
        self.home.join(".config/bettrwrite")
    }

    fn autostart_file(&self) -> PathBuf {
        self.config_home.join("autostart/bettrwrite.desktop")
    }

    fn lock_file(&self) -> Result<PathBuf> {
        let dir = self
            .runtime_dir
            .as_ref()
            .context("XDG_RUNTIME_DIR isn't set. Run this in your desktop session.")?;
        Ok(dir.join("bettrwrite/daemon.lock"))
    }

    fn is_wayland(&self) -> bool {
        (self.env)("WAYLAND_DISPLAY").is_some()
    }
}

pub fn setup(args: SetupArgs) -> Result<()> {
    let interactive = stdin().is_terminal() && !args.yes && !args.api_key_stdin;
    let key = if args.api_key_stdin {
        let mut key = String::new();
        stdin().read_to_string(&mut key)?;
        Some(key.trim().to_owned())
    } else {
        None
    };
    run_setup(&Context::detect()?, &args, key, &Prompt { interactive })
}

pub fn uninstall(args: UninstallArgs) -> Result<()> {
    let interactive = stdin().is_terminal() && !args.yes;
    run_uninstall(&Context::detect()?, &args, &Prompt { interactive })
}

fn run_setup(ctx: &Context, args: &SetupArgs, key: Option<String>, prompt: &Prompt) -> Result<()> {
    if let Some(key) = &key {
        ensure!(
            provider::is_valid_key(key),
            "The API key on standard input is empty or contains spaces or special characters"
        );
    }
    let file = ctx.config_file();
    let existing = match fs::read_to_string(&file) {
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        result => Some(result.with_context(|| format!("Can't read {}", file.display()))?),
    };
    let mut config = match &existing {
        Some(text) => config::parse(text, &file)?,
        None => starting_config(ctx)?,
    };
    choose_provider(&mut config, args, key, existing.is_none(), prompt, ctx.env)?;
    config::validate(&config, &file)?;

    config::create_private_dir(&ctx.config_dir())?;
    let save = |config: &Config| {
        let text = match &existing {
            Some(text) => config::update(text, config, &file)?,
            None => config::render(config),
        };
        config::write_atomic(&file, text.as_bytes(), 0o600)
    };
    save(&config)?;
    println!("Saved {}", file.display());

    // The settings are safe now, so report problems but do the remaining steps
    let mut problems = Vec::new();
    let mut works = true;
    // Shown last, so it isn't overlooked
    let mut warning = None;
    let name = config.general.provider.clone();
    let has_key = provider::has_key(&name, &config.providers[&name]);
    if args.check
        || (prompt.interactive && has_key && prompt.confirm("Try it with a tiny request?", true)?)
    {
        loop {
            let error = match check(&config) {
                Ok(message) => {
                    println!("{message}");
                    break;
                }
                Err(error) => error,
            };
            if prompt.interactive && error.to_string().contains("refused the API key") {
                println!("{error:#}");
                let question = "Another API key (hidden, press Enter to skip)";
                let key = prompt.secret(question)?;
                if provider::is_valid_key(&key) {
                    set_key(&mut config, &name, Some(key));
                    save(&config)?;
                    continue;
                }
            }
            works = false;
            let problem = format!("The settings are saved, but the test failed: {error:#}");
            if args.check {
                problems.push(problem);
            } else {
                warning = Some(problem);
            }
            break;
        }
    } else if !has_key {
        works = false;
        warning = Some(format!(
            "bettrWrite can't work yet: there is no API key for {name}. \
             Run `bettrwrite setup` again to enter one."
        ));
    }

    // Two setups at once would undo each other's steps
    let folder = fs::File::open(ctx.config_dir())?;
    folder.lock().context("Can't lock the settings folder")?;
    let has_old = xbindkeys::has_ours(&ctx.home)?;
    let can_start = !args.no_start && (ctx.env)("DISPLAY").is_some();
    if ctx.is_wayland() {
        print_wayland_help(ctx);
        if has_old {
            retire_on_wayland(ctx, prompt)?;
        }
    } else if has_old && !(works && can_start) {
        let when = if works { "" } else { ", once that is fixed," };
        println!(
            "\nThe old version stays active. To switch to the new one, run `bettrwrite setup` \
             again{when} in your desktop session."
        );
    } else if can_start {
        match start(ctx, &config) {
            Ok(unavailable) => print_hotkeys(&config, &unavailable),
            Err(e) if has_old => problems.push(format!("Kept the old version. {e:#}")),
            Err(e) => problems.push(format!("{e:#}")),
        }
    } else {
        write_autostart(ctx)?;
        if !args.no_start {
            println!("There is no desktop here, so the hotkeys work from the next login");
        }
        print_hotkeys(&config, &Vec::new());
    }
    ensure!(problems.is_empty(), problems.join("\n"));
    if let Some(warning) = warning {
        println!("\n{warning}");
    }
    Ok(())
}

/// Set the key of a provider, and of its copies: imported shortcuts can have one with another model.
fn set_key(config: &mut Config, name: &str, key: Option<String>) {
    let before = config.providers[name].clone();
    for provider in config.providers.values_mut() {
        if (&provider.base_url, &provider.api_key, &provider.api_key_env)
            == (&before.base_url, &before.api_key, &before.api_key_env)
        {
            provider.api_key.clone_from(&key);
        }
    }
}

fn key_page(name: &str) -> Option<&'static str> {
    match name {
        "deepseek" => Some("https://platform.deepseek.com/api_keys"),
        "openai" => Some("https://platform.openai.com/api-keys"),
        _ => None,
    }
}

/// The defaults, with the settings of the shell script version if there are any.
fn starting_config(ctx: &Context) -> Result<Config> {
    let file = ctx.old_config_dir().join("config.json");
    let text = match fs::read_to_string(&file) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(config::defaults()),
        result => result.with_context(|| format!("Can't read {}", file.display()))?,
    };
    let import = import::import(&text).with_context(|| {
        format!(
            "Can't import the old settings from {}. Fix or rename that file",
            file.display()
        )
    })?;
    println!("Imported the old settings from {}", file.display());
    for note in &import.notes {
        println!("  {}", provider::printable(note));
    }
    if import.has_key {
        println!("  That file still contains your API key. Delete it when you no longer need it.");
    }
    Ok(import.config)
}

fn choose_provider(
    config: &mut Config,
    args: &SetupArgs,
    key: Option<String>,
    is_new: bool,
    prompt: &Prompt,
    env: fn(&str) -> Option<String>,
) -> Result<()> {
    let defaults = config::defaults().providers;
    let known: BTreeSet<String> = config
        .providers
        .keys()
        .chain(defaults.keys())
        .cloned()
        .collect();
    let list = known
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");

    let current = &config.general.provider;
    let name = loop {
        let name = match &args.provider {
            Some(name) => name.clone(),
            None => prompt.ask(&format!("AI provider ({list})"), current)?,
        };
        if known.contains(&name) {
            break name;
        }
        ensure!(
            prompt.interactive && args.provider.is_none(),
            "Unknown provider \"{name}\". Use one of: {list}. \
             Others can be added to config.toml by hand."
        );
        println!(
            "Please enter one of: {list}\n\
             For another service, press Ctrl+C and see \"Other providers\" in the README."
        );
    };
    let is_new = is_new || name != *current;
    config.general.provider.clone_from(&name);

    let default_model = defaults.get(&name).map(|provider| provider.model.clone());
    let mut provider = config
        .providers
        .get(&name)
        .cloned()
        .or_else(|| defaults.get(&name).cloned())
        .context("known providers exist")?;
    let before = provider.clone();
    let is_ollama = provider.kind == ProviderKind::Ollama;

    provider.base_url = loop {
        let url = match &args.base_url {
            Some(url) => url.clone(),
            None if is_ollama => prompt.ask("Ollama address", &provider.base_url)?,
            None => break provider.base_url,
        };
        if config::is_http_url(&url) {
            break url;
        }
        let problem = "The address must start with http:// or https://";
        ensure!(prompt.interactive && args.base_url.is_none(), problem);
        println!("{problem}");
    };

    let moved = !config::is_same_server(&before.base_url, &provider.base_url);
    let mut asks_key = !is_ollama;
    if moved {
        // The key belongs to the old address, so the new one must not get it
        let variable = before.api_key_env.as_deref();
        let had_key = before.api_key.is_some() || variable.and_then(env).is_some();
        provider.api_key = None;
        provider.api_key_env = defaults
            .get(&name)
            .filter(|default| config::is_same_server(&default.base_url, &provider.base_url))
            .and_then(|default| default.api_key_env.clone());
        let has_own_key = provider.api_key_env.as_deref().and_then(env).is_some();
        asks_key = had_key || !is_ollama;
        if !config::may_send_key(&provider.base_url) {
            asks_key = false;
            if had_key {
                println!("That address isn't encrypted (http://), so no API key is sent to it.");
            }
        } else if had_key && key.is_none() && !has_own_key {
            ensure!(
                prompt.interactive,
                "The API key for {name} belongs to another address, so it isn't sent to the new \
                 one. Pass the key for the new address with --api-key-stdin."
            );
            println!("The API key you had belongs to another address, so it isn't used here.");
        }
    }
    if key.is_some() {
        provider.api_key = key;
    } else if asks_key {
        let variable = provider.api_key_env.clone();
        let from_env = variable
            .as_deref()
            .and_then(env)
            .map(|key| key.trim().to_owned());
        let from_env = from_env.filter(|key| provider::is_valid_key(key));
        let variable = variable.unwrap_or_default();
        match from_env {
            Some(key) if provider.api_key.is_none() => {
                let question = format!(
                    "Save the key from {variable} in config.toml? \
                     (At login, programs usually don't get variables set in a shell)"
                );
                let save = if prompt.interactive {
                    prompt.confirm(&question, true)?
                } else {
                    // On later runs, a missing key in the file is the user's decision
                    is_new
                };
                if save {
                    println!("Using the API key from {variable}");
                    provider.api_key = Some(key);
                }
            }
            _ if prompt.interactive => {
                let enter = if provider.api_key.is_some() {
                    "press Enter to keep the saved one"
                } else if moved {
                    "press Enter if it needs none"
                } else {
                    "press Enter to skip"
                };
                if let Some(page) = key_page(&name).filter(|_| provider.api_key.is_none() && !moved)
                {
                    println!("Get an API key at {page}");
                }
                loop {
                    let key = prompt.secret(&format!("API key for {name} (hidden, {enter})"))?;
                    if key.is_empty() {
                        break;
                    }
                    if provider::is_valid_key(&key) {
                        provider.api_key = Some(key);
                        break;
                    }
                    println!("That contains spaces or special characters. Please try again.");
                }
            }
            None if provider.api_key.is_none() && !variable.is_empty() => println!(
                "There is no API key for {name} yet. Run `bettrwrite setup` again to enter it."
            ),
            _ => {}
        }
    }

    let model = match &args.model {
        Some(model) => model.clone(),
        None => {
            let mut suggestion = provider.model.clone();
            if is_ollama && (prompt.interactive || default_model.as_ref() == Some(&suggestion)) {
                suggestion = suggest_ollama_model(&provider.base_url, suggestion);
            }
            prompt.ask("Model", &suggestion)?
        }
    };
    config::set_model(&name, &mut provider, model.trim());

    if moved {
        let left = config.providers.iter().filter(|(other, provider)| {
            **other != name && config::is_same_server(&provider.base_url, &before.base_url)
        });
        for (other, _) in left {
            println!("[providers.{other}] in config.toml still uses the old address");
        }
    } else if config.providers.contains_key(&name) {
        set_key(config, &name, provider.api_key.clone());
    }
    config.providers.insert(name, provider);
    Ok(())
}

/// The current model if it is installed, or else the first one that is.
fn suggest_ollama_model(base_url: &str, current: String) -> String {
    let Some(installed) = provider::ollama_models(base_url) else {
        println!("Ollama doesn't answer at {base_url}. Start it before you use bettrWrite.");
        return current;
    };
    let Some(first) = installed.first() else {
        println!("Ollama has no models yet. Install one: ollama pull {current}");
        return current;
    };
    println!("Installed models: {}", installed.join(", "));
    let latest = format!("{current}:latest");
    if installed.contains(&current) || installed.contains(&latest) {
        current
    } else {
        first.clone()
    }
}

fn check(config: &Config) -> Result<String> {
    let name = &config.general.provider;
    println!("Asking {name}…");
    let start = Instant::now();
    // Naming the provider rules out a fallback, which would hide that it doesn't work
    provider::complete(
        config,
        Some(name),
        Mode::Fast,
        "Correct the spelling. Output only the text.",
        "Helo world",
    )?;
    let seconds = start.elapsed().as_secs_f32();
    Ok(format!("It works: {name} answered in {seconds:.1} s"))
}

fn write_autostart(ctx: &Context) -> Result<()> {
    let file = ctx.autostart_file();
    let folder = file.parent().context("Not a file path")?;
    fs::create_dir_all(folder).with_context(|| format!("Can't create {}", folder.display()))?;
    config::write_atomic(&file, desktop_entry(&ctx.program)?.as_bytes(), 0o644)?;
    println!("bettrWrite starts when you log in ({})", file.display());
    Ok(())
}

/// Replace the old version with the running daemon, or keep it if that fails. Returns the hotkeys
/// that don't work, with the reason.
fn start(ctx: &Context, config: &Config) -> Result<Unavailable> {
    let lock = ctx.lock_file()?;
    // Comes first, because the daemon can't use keys that xbindkeys still holds
    let retired = xbindkeys::retire(&ctx.home)?;
    let result = (|| {
        process::stop_daemon(&lock)?;
        // Just for information: the daemon reports the same
        let unavailable = (ctx.check_hotkeys)(&engine::hotkeys(config)).unwrap_or_default();
        let mut command = Command::new(&ctx.program);
        command.arg("daemon").current_dir(&ctx.home);
        process::start_daemon(command, &lock)?;
        // Only now, so the next login doesn't start something that doesn't work
        write_autostart(ctx).inspect_err(|_| {
            let _ = process::stop_daemon(&lock);
        })?;
        Ok(unavailable)
    })();
    match result {
        Ok(unavailable) => {
            retired.done.iter().for_each(|line| println!("{line}"));
            println!("bettrWrite is running");
            Ok(unavailable)
        }
        Err(error) => match retired.undo(&ctx.home) {
            Ok(()) => Err(error),
            Err(undo) => Err(error.context(format!("The old version is incomplete ({undo:#})"))),
        },
    }
}

/// xbindkeys only sees keys pressed in XWayland apps, so the old version half works here. The new
/// one doesn't work at all until people have added its shortcuts, which setup can't check.
fn retire_on_wayland(ctx: &Context, prompt: &Prompt) -> Result<()> {
    println!("\nThe old version still works, but only in apps that use XWayland.");
    if prompt.confirm("Do the new shortcuts work, so it can be removed?", false)? {
        let retired = xbindkeys::retire(&ctx.home)?;
        retired.done.iter().for_each(|line| println!("{line}"));
    } else {
        println!(
            "It stays. Once the new shortcuts work, run `bettrwrite setup` again to remove it."
        );
    }
    Ok(())
}

fn desktop_entry(program: &Path) -> Result<String> {
    let path = program
        .to_str()
        .filter(|path| !path.contains(char::is_control))
        .with_context(|| format!("Move bettrwrite to a simpler path than {program:?}"))?;
    // The desktop entry specification has two levels: quoting of arguments, and escaping of
    // backslashes in any value. `%` starts a field code.
    let mut quoted = String::new();
    for c in path.chars() {
        match c {
            '"' | '`' | '$' => quoted.extend(["\\\\", c.encode_utf8(&mut [0; 4])]),
            '\\' => quoted.push_str("\\\\\\\\"),
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=bettrWrite\n\
         Comment=Hotkeys that fix and rewrite selected text\n\
         Exec=\"{quoted}\" daemon\n\
         Terminal=false\n\
         StartupNotify=false\n"
    ))
}

fn print_hotkeys(config: &Config, unavailable: &Unavailable) {
    println!("\nSelect text in any app and press:");
    let actions = config
        .actions
        .iter()
        .map(|action| (&action.hotkey, action.name.as_str()));
    let general = [
        (&config.hotkeys.menu, "Choose from all actions"),
        (&config.hotkeys.undo, "Undo the last replacement"),
    ];
    for (hotkey, name) in actions.chain(general) {
        if let Some(hotkey) = hotkey {
            let problem = unavailable.iter().find(|(keys, _)| keys == hotkey);
            let problem = problem.map_or(String::new(), |(_, reason)| {
                format!("  (doesn't work: {reason})")
            });
            println!("  {hotkey:<16} {name}{problem}");
        }
    }
}

fn print_wayland_help(ctx: &Context) {
    println!(
        "\nOn Wayland, programs can't set their own hotkeys. In your desktop's keyboard settings,\n\
         add shortcuts for these commands:\n\
         \x20 bettrwrite run fix\n\
         \x20 bettrwrite menu\n\
         \x20 bettrwrite undo\n\
         If a shortcut does nothing, use the full path: {}",
        ctx.program.display()
    );
    let installed = |tool: &str| {
        let path = (ctx.env)("PATH").unwrap_or_default();
        std::env::split_paths(&path).any(|dir| dir.join(tool).is_file())
    };
    if !installed("wl-copy") {
        println!("\nInstall the wl-clipboard package too. bettrWrite needs it.");
    }
    if !installed("wtype") && !installed("ydotool") {
        println!("\nInstall wtype too, or ydotool on GNOME and KDE. bettrWrite needs it to paste.");
    }
}

fn run_uninstall(ctx: &Context, args: &UninstallArgs, prompt: &Prompt) -> Result<()> {
    let has_old = match xbindkeys::has_ours(&ctx.home) {
        Err(e) if args.purge => return Err(e),
        result => result.unwrap_or(false),
    };
    let mut leftovers = Leftovers::find(ctx);
    let mut purge = false;
    if args.purge && (has_old || !leftovers.delete.is_empty()) {
        println!("This deletes your settings and saved API keys:");
        for file in &leftovers.delete {
            println!("  {}", file.display());
        }
        if has_old {
            println!("  and the old version's shortcuts in ~/.xbindkeysrc");
        }
        ensure!(
            args.yes || prompt.interactive,
            "Add --yes to delete these without being asked. Nothing was changed."
        );
        purge = args.yes || prompt.confirm("Delete them?", false)?;
    }

    // Without a runtime folder there can't be a daemon either
    let stopped = match ctx.lock_file() {
        Ok(lock) => process::stop_daemon(&lock),
        Err(_) => Ok(false),
    };
    if let Ok(true) = stopped {
        println!("Stopped bettrWrite");
    }
    let autostart = ctx.autostart_file();
    match fs::remove_file(&autostart) {
        Ok(()) => println!("Removed {}", autostart.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => bail!("Can't remove {}: {e}", autostart.display()),
    }
    stopped?;
    if purge {
        if has_old {
            // Its shortcuts would point to files that are gone, so stop here if this fails
            let retired = xbindkeys::retire(&ctx.home).context("No settings were deleted")?;
            retired.done.iter().for_each(|line| println!("{line}"));
        }
        // The daemon may have written more until it was stopped
        leftovers = Leftovers::find(ctx);
        leftovers.remove(ctx)?;
    } else {
        if ctx.config_file().exists() {
            println!("Kept your settings in {}", ctx.config_dir().display());
        }
        if has_old {
            println!(
                "Kept the old version that uses xbindkeys. To remove it and all settings, run \
                 `bettrwrite uninstall --purge`."
            );
        }
    }
    println!("To finish, delete {}", ctx.program.display());
    Ok(())
}

/// Files of ours that `--purge` deletes.
#[derive(Default)]
struct Leftovers {
    delete: Vec<PathBuf>,
    /// Files that a link among `delete` points to. They are in a folder that people manage
    /// themselves, like a dotfiles repository
    linked: Vec<PathBuf>,
}

impl Leftovers {
    fn find(ctx: &Context) -> Self {
        let mut found = Self::default();
        let settings: &[&str] = &["config.toml", "config.json", "bettrwrite.sh"];
        for folder in BTreeSet::from([ctx.config_dir(), ctx.old_config_dir()]) {
            found.add(&folder, settings);
        }
        if let Some(runtime_dir) = &ctx.runtime_dir {
            let names = ["undo.json", "last-selection", "run.lock", "daemon.lock"];
            found.add(&runtime_dir.join("bettrwrite"), &names);
        }
        found.add(&ctx.state_home.join("bettrwrite"), &["error.log"]);
        // Written by the shell script version
        let old_log = ctx.home.join("bettrwrite_errors.log");
        if fs::symlink_metadata(&old_log).is_ok() {
            found.add_file(old_log);
        }
        found
    }

    fn add(&mut self, folder: &Path, names: &[&str]) {
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        let mut files: Vec<PathBuf> = entries
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                // The second kind is left behind if setup crashes while writing
                names.contains(&&*name) || name.starts_with(".config.toml.tmp-")
            })
            .map(|entry| entry.path())
            .collect();
        files.sort();
        if folder.is_symlink() && !files.is_empty() {
            self.delete.push(folder.to_owned());
            self.linked
                .extend(files.iter().filter_map(|file| fs::canonicalize(file).ok()));
        } else {
            files.into_iter().for_each(|file| self.add_file(file));
        }
    }

    fn add_file(&mut self, file: PathBuf) {
        if file.is_symlink() {
            self.linked.extend(fs::canonicalize(&file).ok());
        }
        self.delete.push(file);
    }

    fn remove(self, ctx: &Context) -> Result<()> {
        let mut problems = Vec::new();
        for file in &self.delete {
            match fs::remove_file(file) {
                Ok(()) => println!("Deleted {}", file.display()),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => problems.push(format!("Can't delete {}: {e}", file.display())),
            }
        }
        let mut folders = BTreeSet::from([ctx.config_dir(), ctx.old_config_dir()]);
        folders.insert(ctx.state_home.join("bettrwrite"));
        folders.extend(ctx.runtime_dir.iter().map(|dir| dir.join("bettrwrite")));
        for folder in folders {
            // Fails if there are other files, which are not ours to delete
            if fs::remove_dir(&folder).is_err() && folder.is_dir() {
                println!("Kept the other files in {}", folder.display());
            }
        }
        for file in &self.linked {
            println!(
                "Kept {}, which your settings were a link to. It can contain API keys.",
                file.display()
            );
        }
        for file in xbindkeys::backups(&ctx.home) {
            println!(
                "Kept {}, your xbindkeys shortcuts from before",
                file.display()
            );
        }
        ensure!(problems.is_empty(), problems.join("\n"));
        Ok(())
    }
}
