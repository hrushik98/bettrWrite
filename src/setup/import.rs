//! Reads the `config.json` of the version that was a shell script.

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use crate::config::{self, Action, Config, Mode, Output};

pub struct Import {
    pub config: Config,
    /// What people should know about the result
    pub notes: Vec<String>,
    pub has_key: bool,
}

/// The shortcut that the installers created. People could change its keys and prompt.
const GRAMMAR: &str = "grammar_correct";
const GRAMMAR_KEYS: &str = "ctrl+e";
/// Its prompt in the last version, and in the ones before
const GRAMMAR_PROMPTS: [&str; 2] = [
    "You are a helpful assistant that corrects grammar and spelling errors in the provided text \
     without changing its meaning or tone. Only fix errors - don't rewrite the text. Keep line \
     breaks and indentation exactly as they are. Output ONLY the corrected text.",
    "You are a helpful assistant that corrects grammar and spelling errors in the provided text \
     without changing its meaning or tone. Only fix errors - don't rewrite the text. Output ONLY \
     the corrected text.",
];

/// A shortcut whose backend we know.
struct Shortcut<'a> {
    id: &'a str,
    backend: &'a str,
    model: &'a str,
    options: toml::Table,
    json: &'a Value,
}

pub fn import(text: &str) -> Result<Import> {
    let json: Value = serde_json::from_str(text).map_err(|e| {
        // Only the position: the message must not quote the file, which holds a key
        anyhow!(
            "it isn't valid JSON (line {}, column {})",
            e.line(),
            e.column()
        )
    })?;
    let mut result = Import {
        config: config::defaults(),
        notes: Vec::new(),
        has_key: false,
    };
    let Import {
        config,
        notes,
        has_key,
    } = &mut result;

    let settings = &json["settings"];
    for (name, provider) in &mut config.providers {
        let setting = |suffix: &str| {
            let value = settings[format!("{name}_{suffix}")].as_str()?.trim();
            (!value.is_empty() && value != "YOUR_OPENAI_API_KEY_OR_NULL").then(|| value.to_owned())
        };
        let key = setting("api_key");
        *has_key |= key.is_some();
        if let Some(url) = setting("base_url") {
            // curl accepted an address without http://
            let plain = format!("http://{url}");
            let url = if url.contains("://") {
                url
            } else if key.is_none() || config::may_send_key(&plain) {
                plain
            } else {
                format!("https://{url}")
            };
            if config::is_http_url(&url) {
                provider.base_url = url;
            } else {
                notes.push(format!("Skipped the {name} address, which isn't valid"));
            }
        }
        if key.is_some() && !config::may_send_key(&provider.base_url) {
            notes.push(format!(
                "Skipped the {name} key: {} starts with http://, so it would be sent unencrypted",
                provider.base_url
            ));
        } else {
            provider.api_key = key;
        }
    }

    let mut shortcuts = Vec::new();
    for json in json["shortcuts"].as_array().into_iter().flatten() {
        let id = json["id"].as_str().unwrap_or_default().trim();
        match read_shortcut(id, json, config) {
            Some(shortcut) => shortcuts.push(shortcut),
            None => notes.push(format!(
                "Skipped the shortcut \"{id}\": its id, backend or prompt is missing"
            )),
        }
    }
    // The first shortcut decides the provider, and the first of each backend decides its model.
    // The grammar shortcut counts as the first.
    shortcuts.sort_by_key(|shortcut| shortcut.id != GRAMMAR);
    for name in ["deepseek", "openai", "ollama"] {
        let lead = shortcuts.iter().find(|shortcut| shortcut.backend == name);
        let provider = config.providers.get_mut(name).context("no such default")?;
        if let Some(lead) = lead.filter(|lead| !lead.model.is_empty()) {
            config::set_model(name, provider, lead.model);
            if provider.careful.is_empty() {
                provider.careful = lead.options.clone();
                provider.fast = lead.options.clone();
            }
        }
    }

    for shortcut in &shortcuts {
        let keys = shortcut.json["keys"].as_str().unwrap_or_default();
        let prompt = shortcut.json["prompt"].as_str().unwrap_or_default().trim();
        if shortcut.id == GRAMMAR && GRAMMAR_PROMPTS.contains(&prompt) {
            import_grammar_keys(keys, config, notes);
            continue;
        }
        if shortcut.id == GRAMMAR {
            notes.push(format!(
                "Your grammar shortcut has its own prompt, so it is the action \"{GRAMMAR}\". \
                 The new action \"fix\" does the same with our prompt"
            ));
        }
        let (provider, mode) = provider_for(shortcut, config);
        let id = unused_id(shortcut.id, config);
        let hotkey = hotkey(keys);
        if hotkey.is_none() {
            notes.push(format!(
                "The action \"{id}\" has no hotkey: \"{keys}\" can't be converted"
            ));
        }
        let hotkey = hotkey.filter(|hotkey| {
            let free = !is_used(hotkey, config);
            if !free {
                notes.push(format!(
                    "The action \"{id}\" has no hotkey: {hotkey} is already used"
                ));
            }
            free
        });
        config.actions.push(Action {
            name: name_from(&id),
            id,
            prompt: prompt.into(),
            hotkey,
            provider: Some(provider),
            mode: Some(mode),
            preview: None,
            output: Output::Replace,
        });
    }
    if let Some(first) = shortcuts.first() {
        config.general.provider = first.backend.to_owned();
    }
    Ok(result)
}

/// The old grammar shortcut with its own prompt becomes `fix`, which has a better one.
fn import_grammar_keys(keys: &str, config: &mut Config, notes: &mut Vec<String>) {
    let new = hotkey(keys).filter(|new| new != GRAMMAR_KEYS);
    let fix = config.actions.iter().position(|action| action.id == "fix");
    let Some(fix) = fix else { return };
    let default = config.actions[fix].hotkey.take();
    let reason = match new {
        Some(new) if !is_used(&new, config) => {
            notes.push(format!(
                "The grammar shortcut is now the action \"fix\", still on {new}, with a new prompt"
            ));
            config.actions[fix].hotkey = Some(new);
            return;
        }
        Some(new) => format!(", because {new} is already used"),
        None if hotkey(keys).is_none() => format!(", because \"{keys}\" can't be converted"),
        None => format!(" (it was {keys}, which other apps use too)"),
    };
    notes.push(format!(
        "The grammar shortcut is now the action \"fix\" on {}, with a new prompt{reason}",
        default.as_deref().unwrap_or("no hotkey"),
    ));
    config.actions[fix].hotkey = default;
}

fn read_shortcut<'a>(id: &'a str, json: &'a Value, config: &Config) -> Option<Shortcut<'a>> {
    let backend = json["backend"].as_str()?;
    let prompt = json["prompt"].as_str()?;
    if id.is_empty() || prompt.trim().is_empty() || !config.providers.contains_key(backend) {
        return None;
    }
    // TOML has no null
    let mut options = json[format!("{backend}_options")].clone();
    if let Some(options) = options.as_object_mut() {
        options.retain(|_, value| !value.is_null());
    }
    Some(Shortcut {
        id,
        backend,
        model: json["model"].as_str().unwrap_or_default().trim(),
        options: toml::Table::try_from(options).unwrap_or_default(),
        json,
    })
}

/// Actions can't have their own model or options, so a shortcut that differs from the provider
/// gets a copy of it.
fn provider_for(shortcut: &Shortcut, config: &mut Config) -> (String, Mode) {
    let base = &config.providers[shortcut.backend];
    let model = if shortcut.model.is_empty() {
        &base.model
    } else {
        shortcut.model
    };
    // Copies made for earlier shortcuts can be shared
    for (name, provider) in &config.providers {
        if provider.base_url == base.base_url && provider.kind == base.kind {
            if provider.model != model {
                continue;
            }
            if provider.careful == shortcut.options {
                return (name.clone(), Mode::Careful);
            }
            if provider.fast == shortcut.options {
                return (name.clone(), Mode::Fast);
            }
        }
    }
    let mut provider = base.clone();
    provider.model = model.to_owned();
    provider.fast = shortcut.options.clone();
    provider.careful = shortcut.options.clone();
    let mut name = format!("{}_{}", shortcut.backend, shortcut.id);
    while config.providers.contains_key(&name) {
        name.push('_');
    }
    config.providers.insert(name.clone(), provider);
    (name, Mode::Careful)
}

fn unused_id(id: &str, config: &Config) -> String {
    let is_free = |id: &String| config.actions.iter().all(|action| action.id != *id);
    std::iter::once(id.to_owned())
        .chain((2..).map(|number| format!("{id}_{number}")))
        .find(is_free)
        .expect("there are endless numbers")
}

fn is_used(hotkey: &str, config: &Config) -> bool {
    let actions = config.actions.iter().map(|action| &action.hotkey);
    actions
        .chain([&config.hotkeys.menu, &config.hotkeys.undo])
        .any(|used| used.as_deref() == Some(hotkey))
}

fn name_from(id: &str) -> String {
    let words = id.replace(['_', '-'], " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => words,
    }
}

/// `control + shift + s` → `ctrl+shift+s`. `None` for mouse buttons, key codes and the like.
pub fn hotkey(keys: &str) -> Option<String> {
    let mut modifiers = [
        ("ctrl", false),
        ("alt", false),
        ("shift", false),
        ("super", false),
    ];
    let mut key = None;
    for part in keys.split('+').map(|part| part.trim().to_lowercase()) {
        let modifier = match part.as_str() {
            "control" | "ctrl" => "ctrl",
            "alt" | "mod1" => "alt",
            "shift" => "shift",
            "mod4" | "super" => "super",
            "" | "release" | "mod2" | "mod3" | "mod5" => return None,
            _ if part.contains(|c: char| c == ':' || c.is_whitespace()) || key.is_some() => {
                return None;
            }
            _ => {
                key = Some(part);
                continue;
            }
        };
        modifiers.iter_mut().find(|(name, _)| *name == modifier)?.1 = true;
    }
    let key = key?;
    let mut parts: Vec<&str> = modifiers.iter().filter(|m| m.1).map(|m| m.0).collect();
    parts.push(&key);
    Some(parts.join("+"))
}
