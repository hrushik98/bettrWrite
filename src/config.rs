//! Configuration at `$XDG_CONFIG_HOME/bettrwrite/config.toml` (default `~/.config`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{ErrorKind, Write as _};
use std::net::IpAddr;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::{env, fs};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub hotkeys: Hotkeys,
    pub providers: BTreeMap<String, Provider>,
    pub actions: Vec<Action>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    /// Key into `providers`
    pub provider: String,
    /// Providers to try, in order, when `provider` is unavailable. Empty = never send text elsewhere.
    pub fallback: Vec<String>,
    pub mode: Mode,
    /// Show the changes and ask before replacing
    pub preview: bool,
    /// Names and jargon that must never be changed
    pub dictionary: Vec<String>,
}

impl Default for General {
    fn default() -> Self {
        Self {
            provider: "deepseek".into(),
            fallback: Vec::new(),
            mode: Mode::Careful,
            preview: false,
            dictionary: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Fast,
    #[default]
    Careful,
}

/// Hotkeys that are not tied to one action. `None` = disabled.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hotkeys {
    pub menu: Option<String>,
    pub undo: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// Any OpenAI-compatible `/chat/completions` API, including DeepSeek
    OpenAi,
    Ollama,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub kind: ProviderKind,
    /// For `openai`, the URL up to but not including `/chat/completions`
    pub base_url: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Environment variable used when `api_key` is not set
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// Extra request fields merged in for `Mode::Fast`
    #[serde(default, skip_serializing_if = "toml::Table::is_empty")]
    pub fast: toml::Table,
    /// Extra request fields merged in for `Mode::Careful`
    #[serde(default, skip_serializing_if = "toml::Table::is_empty")]
    pub careful: toml::Table,
}

fn default_timeout() -> u64 {
    60
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Output {
    /// Replace the selected text
    #[default]
    Replace,
    /// Show the answer in a window, e.g. for "explain"
    Show,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub id: String,
    /// Label in the menu
    pub name: String,
    pub prompt: String,
    /// e.g. `ctrl+alt+e`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<bool>,
    #[serde(default)]
    pub output: Output,
}

pub fn config_dir() -> Result<PathBuf> {
    Ok(xdg_config_home()?.join("bettrwrite"))
}

/// `$XDG_CONFIG_HOME`, which the specification says to ignore unless it is absolute.
pub fn xdg_config_home() -> Result<PathBuf> {
    match env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => Ok(dir),
        _ => Ok(home_dir()?.join(".config")),
    }
}

pub fn home_dir() -> Result<PathBuf> {
    env::home_dir()
        .filter(|home| home.is_absolute())
        .context("Can't find your home folder: set the HOME environment variable")
}

/// Load and validate `config.toml`. Errors must say what to fix, for a notification.
pub fn load() -> Result<Config> {
    load_from(&config_dir()?.join("config.toml"))
}

pub fn load_from(path: &Path) -> Result<Config> {
    let text = match fs::read_to_string(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => bail!(
            "{} doesn't exist yet. Run `bettrwrite setup` to create it.",
            path.display()
        ),
        result => result.with_context(|| format!("Can't read {}", path.display()))?,
    };
    let config = parse(&text, path)?;
    validate(&config, path)?;
    Ok(config)
}

/// Parse without validating. `path` is only used in errors.
pub fn parse(text: &str, path: &Path) -> Result<Config> {
    toml::from_str(text).map_err(|e| {
        // The error's Display quotes the source line, which may hold an API key
        let line = e.span().map_or(String::new(), |span| {
            let before = &text.as_bytes()[..span.start.min(text.len())];
            format!(
                ", line {}",
                before.iter().filter(|b| **b == b'\n').count() + 1
            )
        });
        let mut message = without_values(e.message());
        if message == "duplicate key"
            && let Some(name) = e.span().and_then(|span| text.get(span))
        {
            message = format!("`{}` is already set further up", hide_key(name.trim()));
        }
        anyhow::anyhow!(
            "{}{line}: {message}. Fix that line and try again.",
            path.display(),
        )
    })
}

/// Parser messages can repeat a string from the file, as in `invalid type: string "sk-…", expected
/// struct Provider`. Drop those, and keep names in backticks unless they look like a key.
fn without_values(message: &str) -> String {
    let mut message = message.trim().trim_end_matches('.').replace('\n', ", ");
    if let (Some(start), Some(end)) = (message.find(" string \""), message.rfind('"')) {
        message.replace_range(start + " string".len()..=end, "");
    }
    let parts: Vec<&str> = message
        .split('`')
        .enumerate()
        .map(|(i, part)| if i % 2 == 1 { hide_key(part) } else { part })
        .collect();
    parts.join("`")
}

/// A key pasted in the wrong place must not end up in an error.
fn hide_key(name: &str) -> &str {
    let looks_like_key = name.starts_with("sk-") || name.len() > 30;
    if looks_like_key { "…" } else { name }
}

pub fn validate(config: &Config, path: &Path) -> Result<()> {
    let file = path.display();
    let known: Vec<&str> = config.providers.keys().map(String::as_str).collect();
    ensure!(
        !known.is_empty(),
        "{file} has no [providers.…] section. Run `bettrwrite setup` to add one."
    );
    let known = known.join(", ");
    let check_provider = |name: &String, place: &str| {
        ensure!(
            config.providers.contains_key(name),
            "{file}: {place} is \"{}\", but there is no such provider. Use one of: {known}.",
            hide_key(name)
        );
        Ok(())
    };

    check_provider(&config.general.provider, "`provider` in [general]")?;
    for name in &config.general.fallback {
        check_provider(name, "a `fallback` entry in [general]")?;
    }
    for (name, provider) in &config.providers {
        let place = format!("{file}: [providers.{name}]");
        ensure!(
            is_http_url(&provider.base_url),
            "{place}: `base_url` must be a web address like https://api.example.com/v1."
        );
        let has_key = provider
            .api_key
            .as_ref()
            .is_some_and(|key| !key.trim().is_empty());
        ensure!(
            !has_key || may_send_key(&provider.base_url),
            "{place}: `base_url` starts with http://, so your API key would be sent unencrypted. \
             Use https://, or remove `api_key` if that server needs none."
        );
        ensure!(
            !provider.model.trim().is_empty(),
            "{place}: `model` is empty. Enter the name of the model to use."
        );
        ensure!(
            provider.timeout_secs > 0,
            "{place}: `timeout_secs` must be at least 1."
        );
    }
    for (i, action) in config.actions.iter().enumerate() {
        ensure!(
            !action.id.trim().is_empty(),
            "{file}: the `id` of action {} (\"{}\") is empty. Give it a short name like \"fix\".",
            i + 1,
            action.name
        );
        ensure!(
            config.actions[..i].iter().all(|a| a.id != action.id),
            "{file}: two actions have the id \"{}\". Rename or remove one of them.",
            action.id
        );
        if let Some(name) = &action.provider {
            check_provider(name, &format!("`provider` of the action \"{}\"", action.id))?;
        }
    }
    Ok(())
}

pub fn is_http_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    rest.is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
        && ureq::http::Uri::try_from(url).is_ok()
}

/// Whether an address can only be this computer. Names other than `localhost` could be anywhere.
pub fn is_loopback(url: &str) -> bool {
    let Ok(uri) = ureq::http::Uri::try_from(url) else {
        return false;
    };
    let host = uri.host().unwrap_or_default();
    let address = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || address
            .parse::<IpAddr>()
            .is_ok_and(|address| address.to_canonical().is_loopback())
}

/// Private network addresses don't count as safe: they are the same in a home and in a café, where
/// others can read along.
pub fn may_send_key(url: &str) -> bool {
    url.starts_with("https://") || is_loopback(url)
}

/// Whether two addresses lead to the same server.
pub fn is_same_server(a: &str, b: &str) -> bool {
    let server = |url: &str| {
        let uri = ureq::http::Uri::try_from(url).ok()?;
        let port = uri.port_u16();
        let default = if uri.scheme_str() == Some("https") {
            443
        } else {
            80
        };
        Some((uri.host()?.to_lowercase(), port.unwrap_or(default)))
    };
    server(a).is_some() && server(a) == server(b)
}

const DEEPSEEK_URL: &str = "https://api.deepseek.com";
const OPENAI_URL: &str = "https://api.openai.com/v1";

/// What `bettrwrite setup` starts from. The only place with default models and prompts.
pub fn defaults() -> Config {
    use ProviderKind::{Ollama, OpenAi};
    let provider =
        |kind, base_url: &str, model: &str, key_env: Option<&str>, fast, careful| Provider {
            kind,
            base_url: base_url.into(),
            model: model.into(),
            api_key: None,
            api_key_env: key_env.map(Into::into),
            timeout_secs: default_timeout(),
            fast,
            careful,
        };
    let deepseek = provider(
        OpenAi,
        DEEPSEEK_URL,
        "deepseek-flash",
        Some("DEEPSEEK_API_KEY"),
        toml::toml! {
            thinking = { type = "disabled" }
            temperature = 0.3
        },
        // Low effort catches errors that "disabled" misses, for 1 to 4 extra seconds
        toml::toml! {
            thinking = { type = "enabled" }
            reasoning_effort = "low"
            temperature = 0.3
        },
    );
    // No temperature: OpenAI rejects it when the model reasons
    let openai = provider(
        OpenAi,
        OPENAI_URL,
        "gpt-6-luna",
        Some("OPENAI_API_KEY"),
        toml::toml! { reasoning_effort = "none" },
        toml::toml! { reasoning_effort = "low" },
    );
    // `think = true` is an error for models that can't, so careful leaves it to the model
    let ollama = provider(
        Ollama,
        "http://localhost:11434",
        "llama3.2",
        None,
        toml::toml! {
            think = false
            temperature = 0.3
        },
        toml::toml! { temperature = 0.3 },
    );

    let action = |id: &str, name: &str, prompt: &str| Action {
        id: id.into(),
        name: name.into(),
        prompt: prompt.into(),
        hotkey: None,
        provider: None,
        mode: None,
        preview: None,
        output: Output::Replace,
    };
    let fix = "Correct the grammar and spelling of the text without changing its meaning or tone. \
        Only fix errors, don't rewrite. Keep line breaks and indentation exactly as they are.";

    Config {
        general: General::default(),
        hotkeys: Hotkeys {
            menu: Some("ctrl+alt+space".into()),
            undo: Some("ctrl+alt+z".into()),
        },
        providers: [
            ("deepseek", deepseek),
            ("openai", openai),
            ("ollama", ollama),
        ]
        .map(|(name, provider)| (name.to_owned(), provider))
        .into(),
        actions: vec![
            Action {
                hotkey: Some("ctrl+alt+e".into()),
                mode: Some(Mode::Careful),
                ..action("fix", "Fix grammar and spelling", fix)
            },
            Action {
                hotkey: Some("ctrl+alt+q".into()),
                mode: Some(Mode::Fast),
                ..action("fix_fast", "Quick fix", fix)
            },
            action(
                "shorten",
                "Shorten",
                "Make the text shorter and clearer. Keep every important fact, the tone and the \
                 language.",
            ),
            action(
                "formal",
                "Make formal",
                "Rewrite the text in a polite, professional tone. Keep its meaning, language and \
                 approximate length.",
            ),
            action(
                "translate",
                "Translate to English",
                "Translate the text to English. Keep its tone, line breaks and formatting.",
            ),
            Action {
                output: Output::Show,
                ..action(
                    "explain",
                    "Explain",
                    "Explain the text in simple words. Be brief, and explain technical terms.",
                )
            },
        ],
    }
}

/// Change the model, and with it the request fields that only fit the default model.
pub fn set_model(name: &str, provider: &mut Provider, model: &str) {
    if name == "openai" {
        // `reasoning_effort` is an error for OpenAI's models that don't reason, like gpt-4o
        let default = &defaults().providers[name];
        let fields_for = |model: &str| {
            if model == default.model {
                (default.fast.clone(), default.careful.clone())
            } else {
                Default::default()
            }
        };
        if (provider.fast.clone(), provider.careful.clone()) == fields_for(&provider.model) {
            (provider.fast, provider.careful) = fields_for(model);
        }
    }
    provider.model = model.to_owned();
}

/// A complete new `config.toml`, with comments for people who edit it by hand.
pub fn render(config: &Config) -> String {
    let General {
        provider,
        fallback,
        mode,
        preview,
        dictionary,
    } = &config.general;
    let mut out = format!(
        r#"# bettrWrite settings. Edit them here, or run `bettrwrite setup` again to change the
# provider, model or API key. After changing a hotkey, run `bettrwrite setup --yes`.
# This file can contain API keys, so don't share it.

[general]
# One of the [providers.…] below
provider = {}
# Providers to try, in order, when that one can't be reached. Your text is sent to them too, except
# for actions that name their own provider: those never use another one.
fallback = {}
# "careful" finds more errors, "fast" answers sooner. An action can set its own.
mode = {}
# Show the changes and ask before replacing the text
preview = {preview}
# Names and words that must never be changed, e.g. ["bettrWrite", "kubectl"]
dictionary = {}

# Remove a line to turn that hotkey off
[hotkeys]
"#,
        inline(provider),
        inline(fallback),
        inline(mode),
        inline(dictionary),
    );
    for (key, value) in [
        ("menu", &config.hotkeys.menu),
        ("undo", &config.hotkeys.undo),
    ] {
        if let Some(value) = value {
            let _ = writeln!(out, "{key} = {}", inline(value));
        }
    }

    out.push_str(
        r#"
# kind = "openai" works with every API that offers /chat/completions, "ollama" with local models.
# The key is `api_key` or, without that, the environment variable named in `api_key_env`. With a
# key, the address has to start with https://, except on this computer.
# `fast` and `careful` are extra request fields for each mode; what is allowed depends on the model.
"#,
    );
    for (name, provider) in &config.providers {
        out.push_str(&render_provider(name, provider));
        out.push('\n');
    }

    out.push_str(
        r#"# Actions appear in the menu in this order. Copy one and change it to add your own.
# Optional: hotkey = "ctrl+alt+s", provider = "…", mode = "fast", preview = true, and
# output = "show" to read the answer in a window instead of replacing the text.
"#,
    );
    for action in &config.actions {
        out.push_str("[[actions]]\n");
        out.push_str(&fields(action));
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    out.push('\n');
    out
}

fn render_provider(name: &str, provider: &Provider) -> String {
    let header = toml_edit::Key::new(name);
    format!("[providers.{header}]\n{}", fields(provider))
}

/// One `key = value` line per field, with tables inline.
fn fields(value: &impl Serialize) -> String {
    let table = toml::Table::try_from(value).expect("config types always serialize");
    // Easier to read than the table's alphabetical order
    let order = [
        "id",
        "name",
        "prompt",
        "hotkey",
        "output",
        "kind",
        "base_url",
        "model",
        "api_key",
        "api_key_env",
        "timeout_secs",
    ];
    let mut entries: Vec<_> = table.iter().collect();
    entries.sort_by_key(|(key, _)| order.iter().position(|k| k == key).unwrap_or(order.len()));
    entries
        .into_iter()
        .filter(|(key, value)| !(*key == "output" && value.as_str() == Some("replace")))
        .fold(String::new(), |mut out, (key, value)| {
            let _ = writeln!(out, "{key} = {value}");
            out
        })
}

fn inline(value: &impl Serialize) -> String {
    toml::Value::try_from(value)
        .expect("config types always serialize")
        .to_string()
}

/// Change the provider choice and the providers in an existing `config.toml`, leaving the rest,
/// including comments, as it is.
pub fn update(text: &str, new: &Config, path: &Path) -> Result<String> {
    let old = parse(text, path)?;
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .ok()
        .with_context(|| format!("Can't edit {}", path.display()))?;
    let structure = || format!("{} has an unexpected structure", path.display());

    if old.general.provider != new.general.provider {
        let general = doc
            .entry("general")
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .with_context(structure)?;
        set(general, "provider", new.general.provider.as_str().into());
    }
    for (name, provider) in &new.providers {
        if old.providers.get(name) == Some(provider) {
            continue;
        }
        let mut rendered: toml_edit::DocumentMut = render_provider(name, provider).parse()?;
        let mut item = rendered["providers"]
            .as_table_mut()
            .and_then(|t| t.remove(name))
            .with_context(structure)?;
        let mut parent = toml_edit::Table::new();
        parent.set_implicit(true);
        let providers = doc
            .entry("providers")
            .or_insert(toml_edit::Item::Table(parent))
            .as_table_like_mut()
            .with_context(structure)?;
        if let Some(existing) = providers.get_mut(name) {
            let existing = existing.as_table_like_mut().with_context(structure)?;
            let wanted = item.as_table_like().with_context(structure)?;
            let current = toml::Table::try_from(&old.providers[name])?;
            let target = toml::Table::try_from(provider)?;
            for (key, value) in wanted.iter() {
                if current.get(key) != target.get(key) {
                    let value = value.as_value().with_context(structure)?;
                    set(existing, key, value.clone());
                }
            }
            for key in current.keys().filter(|key| !target.contains_key(*key)) {
                existing.remove(key);
            }
        } else {
            if let Some(table) = item.as_table_mut() {
                table.set_position(None);
                table.decor_mut().set_prefix("\n");
            }
            providers.insert(name, item);
        }
    }

    let text = doc.to_string();
    ensure!(
        parse(&text, path)? == *new,
        "Can't update {} automatically. Change the provider settings in it by hand.",
        path.display()
    );
    Ok(text)
}

/// Set a value but keep the comments above and behind the old one.
fn set(table: &mut dyn toml_edit::TableLike, key: &str, mut value: toml_edit::Value) {
    match table.get_mut(key).and_then(|item| item.as_value_mut()) {
        Some(old) => {
            *value.decor_mut() = old.decor().clone();
            *old = value;
        }
        None => {
            table.insert(key, toml_edit::Item::Value(value));
        }
    }
}

/// Create the folder readable only by this user, and tighten it if it exists.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .and_then(|()| fs::set_permissions(dir, fs::Permissions::from_mode(0o700)))
        .with_context(|| format!("Can't create the folder {}", dir.display()))
}

/// Follow a symlink, which people use to keep settings in a dotfiles folder. The file it points to
/// doesn't have to exist yet.
pub fn link_target(path: &Path) -> Result<PathBuf> {
    let mut target = path.to_owned();
    // The same limit as the kernel's
    for _ in 0..40 {
        match fs::read_link(&target) {
            Ok(next) => target = target.parent().unwrap_or(Path::new("/")).join(next),
            Err(_) => return Ok(target),
        }
    }
    bail!("{} is a symlink that leads to itself", path.display())
}

/// Replace a file in one step, so a crash or full disk never leaves half of it.
pub fn write_atomic(path: &Path, content: &[u8], mode: u32) -> Result<()> {
    let target = link_target(path)?;
    let mut name = std::ffi::OsString::from(".");
    name.push(target.file_name().context("Not a file name")?);
    name.push(format!(".tmp-{}", std::process::id()));
    let temp = target.with_file_name(name);

    let write = || -> std::io::Result<()> {
        // A leftover from a crash could have other permissions
        match fs::remove_file(&temp) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temp)?;
        file.write_all(content)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&temp, &target)
    };
    write()
        .inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })
        .with_context(|| format!("Can't write {}", path.display()))
}

#[cfg(test)]
mod tests;
