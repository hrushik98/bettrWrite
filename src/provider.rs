//! Talks to the AI providers over HTTP, in-process (no `curl`, so keys never appear in `ps`).

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value, json};

use crate::config::{self, Config, Mode, Provider, ProviderKind};

pub struct Reply {
    pub text: String,
    /// Key of the provider that answered; differs from the first choice after a fallback
    pub provider: String,
}

/// Send `system` and `user` to `own`, the provider that an action names (a key in
/// `config.providers`), and only there: someone who picks a local model for private text must not
/// see it go elsewhere. With `None`, use `config.general.provider`, then
/// `config.general.fallback` in order, but only when a provider is unavailable
/// (network error, timeout, HTTP 429 or 5xx). A bad key or bad request is returned as is.
pub fn complete(
    config: &Config,
    own: Option<&str>,
    mode: Mode,
    system: &str,
    user: &str,
) -> Result<Reply> {
    complete_with(config, own, mode, system, user, &|name| {
        std::env::var(name).ok()
    })
}

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

fn complete_with(
    config: &Config,
    own: Option<&str>,
    mode: Mode,
    system: &str,
    user: &str,
    env: Env,
) -> Result<Reply> {
    let mut failures: Vec<String> = Vec::new();
    let mut tried: Vec<&str> = Vec::new();
    let (first, fallback) = match own {
        Some(own) => (own, &[][..]),
        None => (
            config.general.provider.as_str(),
            &config.general.fallback[..],
        ),
    };
    for name in std::iter::once(first).chain(fallback.iter().map(String::as_str)) {
        if tried.contains(&name) {
            continue;
        }
        tried.push(name);
        let Some(provider) = config.providers.get(name) else {
            bail!("There is no provider \"{name}\" in config.toml");
        };
        match request(name, provider, mode, system, user, env) {
            Ok(text) => {
                return Ok(Reply {
                    text,
                    provider: name.to_owned(),
                });
            }
            Err(failure) => {
                failures.push(failure.message);
                if !failure.unavailable {
                    break;
                }
            }
        }
    }
    Err(anyhow!(failures.join("\nThen ")))
}

struct Failure {
    message: String,
    /// Another provider may work, as opposed to a problem the user has to fix
    unavailable: bool,
}

fn fatal(message: String) -> Failure {
    Failure {
        message,
        unavailable: false,
    }
}

fn unavailable(message: String) -> Failure {
    Failure {
        message,
        unavailable: true,
    }
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

fn agent(base_url: &str, timeout: Duration) -> ureq::Agent {
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(CONNECT_TIMEOUT.min(timeout)))
        // A redirect could send the key and the text to another host
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false);
    if config::is_loopback(base_url) {
        // A proxy from the environment would get to see the text, and can't reach this computer
        config = config.proxy(None);
    }
    config.build().into()
}

fn request(
    name: &str,
    provider: &Provider,
    mode: Mode,
    system: &str,
    user: &str,
    env: Env,
) -> Result<String, Failure> {
    let key = api_key(name, provider, env).map_err(fatal)?;
    let base = provider.base_url.trim_end_matches('/');
    let (url, body) = match provider.kind {
        ProviderKind::OpenAi => (
            format!("{base}/chat/completions"),
            openai_body(provider, mode, system, user),
        ),
        ProviderKind::Ollama => (
            format!("{base}/api/chat"),
            ollama_body(provider, mode, system, user),
        ),
    };

    let timeout = Duration::from_secs(provider.timeout_secs);
    let mut request = agent(base, timeout)
        .post(&url)
        .header("Content-Type", "application/json");
    if let Some(key) = &key {
        request = request.header("Authorization", format!("Bearer {key}"));
    }

    let network = |e: ureq::Error| network_failure(name, provider, e);
    let mut response = request.send(body.to_string()).map_err(network)?;
    let status = response.status().as_u16();
    if (300..400).contains(&status) {
        return Err(fatal(format!(
            "{name} redirects to another address, which bettrWrite doesn't follow to keep your \
             key safe. Check `base_url` in config.toml."
        )));
    }
    let bytes = response.body_mut().read_to_vec().map_err(network)?;
    let json: Option<Value> = serde_json::from_slice(&bytes).ok();

    let detail = json.as_ref().and_then(error_message).map(|message| {
        let message = match &key {
            Some(key) => printable(message).replace(key.as_str(), "[key]"),
            None => message.to_owned(),
        };
        shorten(&message)
    });
    if status != 200 {
        let detail = detail.map_or(String::new(), |d| format!(": {d}"));
        return Err(match status {
            401 | 403 => fatal(format!(
                "{name} refused the API key (HTTP {status}){detail}\n\
                 Run `bettrwrite setup` to change the key."
            )),
            429 => unavailable(format!(
                "{name} is limiting requests (HTTP {status}){detail}"
            )),
            500.. => unavailable(format!("{name} has a problem (HTTP {status}){detail}")),
            _ => fatal(format!(
                "{name} didn't accept the request (HTTP {status}){detail}"
            )),
        });
    }
    if let Some(detail) = detail {
        return Err(fatal(format!("{name} reports an error: {detail}")));
    }
    let json = json.ok_or_else(|| {
        fatal(format!(
            "{name} sent something that isn't an AI answer. Check `base_url` in config.toml."
        ))
    })?;
    let text = match provider.kind {
        ProviderKind::OpenAi => openai_text(name, &json),
        ProviderKind::Ollama => ollama_text(name, &json),
    }?;
    let text = without_thinking(text, user);
    if text.trim().is_empty() {
        return Err(fatal(format!("{name} sent an empty answer")));
    }
    Ok(text.to_owned())
}

fn api_key(name: &str, provider: &Provider, env: Env) -> Result<Option<String>, String> {
    let present = |key: String| Some(key.trim().to_owned()).filter(|key| !key.is_empty());
    let key = provider.api_key.clone().and_then(present).or_else(|| {
        let variable = provider.api_key_env.as_deref()?;
        env(variable).and_then(present)
    });
    match (&key, &provider.api_key_env) {
        (Some(key), _) if !is_valid_key(key) => Err(format!(
            "The API key for {name} contains spaces or special characters. \
             Run `bettrwrite setup` to enter it again."
        )),
        // `validate` only sees keys in the file, not those from the environment
        (Some(_), _) if !config::may_send_key(&provider.base_url) => Err(format!(
            "The address of {name} starts with http://, so your API key would be sent unencrypted. \
             Use https:// for `base_url` in config.toml."
        )),
        // Without `api_key_env` it's a server that needs no key
        (None, Some(variable)) => Err(format!(
            "There is no API key for {name}. Run `bettrwrite setup` to enter one, or set {variable}."
        )),
        _ => Ok(key),
    }
}

/// Whether a request can work at all, as far as the key goes.
pub fn has_key(name: &str, provider: &Provider) -> bool {
    api_key(name, provider, &|variable| std::env::var(variable).ok()).is_ok()
}

pub fn is_valid_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic())
}

fn extras(provider: &Provider, mode: Mode) -> Map<String, Value> {
    let table = match mode {
        Mode::Fast => &provider.fast,
        Mode::Careful => &provider.careful,
    };
    match serde_json::to_value(table) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn messages(system: &str, user: &str) -> Value {
    json!([
        { "role": "system", "content": system },
        { "role": "user", "content": user },
    ])
}

fn openai_body(provider: &Provider, mode: Mode, system: &str, user: &str) -> Value {
    let mut body = Map::from_iter([("model".into(), json!(provider.model))]);
    body.extend(extras(provider, mode));
    body.insert("messages".into(), messages(system, user));
    body.insert("stream".into(), json!(false));
    body.into()
}

/// Fields that Ollama expects next to `options`; everything else, like `temperature` or
/// `num_ctx`, is a model option.
const OLLAMA_TOP_LEVEL: [&str; 6] = [
    "model",
    "format",
    "keep_alive",
    "think",
    "truncate",
    "shift",
];

fn ollama_body(provider: &Provider, mode: Mode, system: &str, user: &str) -> Value {
    // By default Ollama silently drops the start of a text that exceeds the context size
    let mut body = Map::from_iter([
        ("model".into(), json!(provider.model)),
        ("truncate".into(), json!(false)),
        ("shift".into(), json!(false)),
    ]);
    let mut options = Map::new();
    for (key, value) in extras(provider, mode) {
        match value {
            Value::Object(map) if key == "options" => options.extend(map),
            value if OLLAMA_TOP_LEVEL.contains(&key.as_str()) => {
                body.insert(key, value);
            }
            value => {
                options.insert(key, value);
            }
        }
    }
    body.insert("options".into(), options.into());
    body.insert("messages".into(), messages(system, user));
    body.insert("stream".into(), json!(false));
    body.into()
}

fn openai_text<'a>(name: &str, json: &'a Value) -> Result<&'a str, Failure> {
    let choice = &json["choices"][0];
    match choice["finish_reason"].as_str() {
        // Some compatible servers leave it out or use their own word for a normal end
        None | Some("" | "stop" | "eos" | "eos_token" | "stop_sequence" | "end_turn") => {}
        Some("length" | "max_tokens") => return Err(cut_off(name)),
        Some("content_filter") => {
            return Err(fatal(format!("{name} blocked the answer (content filter)")));
        }
        Some("insufficient_system_resource" | "aborted") => {
            return Err(unavailable(format!("{name} is overloaded and stopped")));
        }
        Some(other) => {
            return Err(fatal(format!(
                "{name} stopped before the end ({})",
                shorten(other)
            )));
        }
    }
    let refusal = choice["message"]["refusal"].as_str();
    if let Some(refusal) = refusal.filter(|r| !r.is_empty()) {
        return Err(fatal(format!("{name} refused: {}", shorten(refusal))));
    }
    Ok(choice["message"]["content"].as_str().unwrap_or_default())
}

fn ollama_text<'a>(name: &str, json: &'a Value) -> Result<&'a str, Failure> {
    if json["done_reason"] == "length" || json["done"] == false {
        return Err(cut_off(name));
    }
    Ok(json["message"]["content"].as_str().unwrap_or_default())
}

/// Names of the installed models, or `None` if Ollama isn't running.
pub fn ollama_models(base_url: &str) -> Option<Vec<String>> {
    let url = format!("{}/api/tags", base_url.trim_end_matches('/'));
    let request = agent(base_url, Duration::from_secs(3)).get(&url);
    let json: Value = request.call().ok()?.body_mut().read_json().ok()?;
    let names = json["models"].as_array()?.iter();
    Some(
        names
            .filter_map(|model| Some(model["name"].as_str()?.to_owned()))
            // The names are shown in the terminal, and no real one has such characters
            .filter(|name| *name == printable(name))
            .collect(),
    )
}

fn cut_off(name: &str) -> Failure {
    fatal(format!(
        "The answer from {name} was cut off, so nothing was changed. Select a shorter text."
    ))
}

/// Some local models put their reasoning in front of the answer.
fn without_thinking<'a>(text: &'a str, user: &str) -> &'a str {
    let is_thinking = |s: &str| s.trim_start().starts_with("<think>");
    if !is_thinking(text) || is_thinking(user) {
        return text;
    }
    text.split_once("</think>")
        .map_or("", |(_, answer)| answer.trim_start())
}

/// `{"error": {"message": …}}` or, from Ollama, `{"error": …}`
fn error_message(json: &Value) -> Option<&str> {
    let error = json.get("error").filter(|error| !error.is_null())?;
    let message = error["message"].as_str().or(error.as_str());
    Some(message.unwrap_or("no details"))
}

/// Text from a server, without the control characters that could retitle or rewrite a terminal, and
/// without the marks that make text display in another order than it has.
pub fn printable(text: &str) -> String {
    let is_mark = |c| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.replace(|c: char| c.is_control() || is_mark(c), " ")
}

fn shorten(message: &str) -> String {
    const MAX: usize = 300;
    let message = printable(message);
    let message = message.trim();
    match message.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}…", &message[..end]),
        None => message.to_owned(),
    }
}

fn network_failure(name: &str, provider: &Provider, error: ureq::Error) -> Failure {
    use ureq::{Error, Timeout};
    let ollama = provider.kind == ProviderKind::Ollama;
    let hint = if ollama { ". Is Ollama running?" } else { "" };
    match error {
        Error::Timeout(Timeout::Resolve | Timeout::Connect) => {
            unavailable(format!("Can't connect to {name}: no answer{hint}"))
        }
        Error::Timeout(_) => unavailable(format!(
            "{name} took longer than {} seconds",
            provider.timeout_secs
        )),
        Error::HostNotFound => unavailable(format!(
            "Can't find the server of {name}. Check your internet connection."
        )),
        Error::BadUri(_) | Error::Http(_) => fatal(format!(
            "The `base_url` of {name} in config.toml isn't a valid address"
        )),
        Error::InvalidProxyUrl => fatal("The proxy address in your environment is invalid".into()),
        Error::BodyExceedsLimit(_) => fatal(format!("The answer from {name} is too long")),
        Error::Io(e) if e.to_string().contains("lookup address") => unavailable(format!(
            "Can't find the server of {name}. Check your internet connection."
        )),
        Error::Io(e) => unavailable(format!(
            "Can't reach {name}: {}{hint}",
            shorten(&e.to_string())
        )),
        e => unavailable(format!("Can't reach {name}: {}", shorten(&e.to_string()))),
    }
}

#[cfg(test)]
mod tests;
