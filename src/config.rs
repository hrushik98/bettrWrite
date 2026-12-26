//! Configuration at `$XDG_CONFIG_HOME/bettrwrite/config.toml` (default `~/.config`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Result, bail};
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
    bail!("not implemented")
}

/// Load and validate `config.toml`. Errors must say what to fix, for a notification.
pub fn load() -> Result<Config> {
    bail!("not implemented")
}
