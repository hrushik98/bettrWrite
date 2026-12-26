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

/// Everything setup needs to know about the system, so tests can use folders of their own.
struct Context {
    home: PathBuf,
    config_home: PathBuf,
    runtime_dir: Option<PathBuf>,
    program: PathBuf,
    env: fn(&str) -> Option<String>,
    check_hotkeys: fn(&[Hotkey]) -> Result<Vec<(String, String)>>,
}

impl Context {
    fn detect() -> Result<Self> {
        ensure!(
            !rustix::process::getuid().is_root(),
            "Run this as your normal user, without sudo"
        );
        let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        Ok(Self {
            home: config::home_dir()?,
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
                    set_key(&mut config, &name, key);
                    save(&config)?;
                    continue;
                }
            }
            let problem = format!("The settings are saved, but the test failed: {error:#}");
            if args.check {
                problems.push(problem);
            } else {
                warning = Some(problem);
            }
            break;
        }
    } else if !has_key {
        warning = Some(format!(
            "bettrWrite can't work yet: there is no API key for {name}. \
             Run `bettrwrite setup` again to enter one."
        ));
    }
    match xbindkeys::retire(&ctx.home) {
        Ok(done) => done.iter().for_each(|line| println!("{line}")),
        Err(e) => problems.push(format!("The old version is still active: {e:#}")),
    }
    if ctx.is_wayland() {
        print_wayland_help(ctx);
    } else {
        match start_at_login(ctx, args.no_start, &config) {
            Ok(unavailable) => print_hotkeys(&config, &unavailable),
            Err(e) => problems.push(format!("{e:#}")),
        }
    }
    ensure!(problems.is_empty(), problems.join("\n"));
    if let Some(warning) = warning {
        println!("\n{warning}");
    }
    Ok(())
}

/// Imported shortcuts can have a copy of the provider with another model, so change those too.
fn set_key(config: &mut Config, name: &str, key: String) {
    let before = config.providers[name].clone();
    for provider in config.providers.values_mut() {
        if (&provider.base_url, &provider.api_key, &provider.api_key_env)
            == (&before.base_url, &before.api_key, &before.api_key_env)
        {
            provider.api_key = Some(key.clone());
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
        println!("  {note}");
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
    let mut defaults = config::defaults().providers;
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
        .or_else(|| defaults.remove(&name))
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

    if key.is_some() {
        provider.api_key = key;
    } else if !is_ollama {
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
                } else {
                    "press Enter to skip"
                };
                if let Some(page) = key_page(&name).filter(|_| provider.api_key.is_none()) {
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

    // Imported shortcuts can have a copy of this provider with another model
    for other in config.providers.values_mut() {
        if (&other.base_url, &other.api_key, &other.api_key_env)
            == (&before.base_url, &before.api_key, &before.api_key_env)
        {
            other.api_key.clone_from(&provider.api_key);
        }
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
    let mut config = config.clone();
    // A fallback would hide that the chosen provider doesn't work
    config.general.fallback.clear();
    let name = &config.general.provider;
    println!("Asking {name}…");
    let start = Instant::now();
    provider::complete(
        &config,
        name,
        Mode::Fast,
        "Correct the spelling. Output only the text.",
        "Helo world",
    )?;
    let seconds = start.elapsed().as_secs_f32();
    Ok(format!("It works: {name} answered in {seconds:.1} s"))
}

/// Returns the hotkeys that don't work, with the reason.
fn start_at_login(ctx: &Context, no_start: bool, config: &Config) -> Result<Vec<(String, String)>> {
    let file = ctx.autostart_file();
    let folder = file.parent().context("Not a file path")?;
    fs::create_dir_all(folder).with_context(|| format!("Can't create {}", folder.display()))?;
    config::write_atomic(&file, desktop_entry(&ctx.program)?.as_bytes(), 0o644)?;
    println!("bettrWrite starts when you log in ({})", file.display());

    if no_start {
        return Ok(Vec::new());
    }
    if (ctx.env)("DISPLAY").is_none() {
        println!("There is no desktop here, so the hotkeys work from the next login");
        return Ok(Vec::new());
    }
    let lock = ctx.lock_file()?;
    process::stop_daemon(&lock)?;
    // Just for information: the daemon reports the same
    let unavailable = (ctx.check_hotkeys)(&engine::hotkeys(config)).unwrap_or_default();
    let mut command = Command::new(&ctx.program);
    command.arg("daemon").current_dir(&ctx.home);
    process::start_daemon(command, &lock)?;
    println!("bettrWrite is running");
    Ok(unavailable)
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

fn print_hotkeys(config: &Config, unavailable: &[(String, String)]) {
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
    let settings = if args.purge {
        settings_files(ctx)
    } else {
        Vec::new()
    };
    let mut purge = false;
    if !settings.is_empty() {
        println!("Your settings and saved API keys:");
        settings
            .iter()
            .for_each(|file| println!("  {}", file.display()));
        ensure!(
            args.yes || prompt.interactive,
            "Add --yes to delete these files without being asked. Nothing was changed."
        );
        purge = args.yes || prompt.confirm("Delete these files?", false)?;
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
    if purge {
        for file in &settings {
            fs::remove_file(file).with_context(|| format!("Can't delete {}", file.display()))?;
        }
        for folder in [ctx.config_dir(), ctx.old_config_dir()] {
            // Fails if someone keeps other files there, which are not ours to delete
            let _ = fs::remove_dir(folder);
        }
        println!("Deleted the settings");
    } else if ctx.config_file().exists() {
        println!("Kept your settings in {}", ctx.config_dir().display());
    }
    stopped?;
    println!("To finish, delete {}", ctx.program.display());
    Ok(())
}

/// Our files in the config folders, including those of the shell script version.
fn settings_files(ctx: &Context) -> Vec<PathBuf> {
    let folders = BTreeSet::from([ctx.config_dir(), ctx.old_config_dir()]);
    let mut files: Vec<PathBuf> = folders
        .iter()
        .filter_map(|folder| fs::read_dir(folder).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            ["config.toml", "config.json", "bettrwrite.sh"].contains(&&*name)
                // Left behind if setup crashed while writing
                || name.starts_with(".config.toml.tmp-")
        })
        .map(|entry| entry.path())
        .collect();
    files.sort();
    files
}
