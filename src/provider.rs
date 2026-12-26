//! Talks to the AI providers over HTTP, in-process (no `curl`, so keys never appear in `ps`).

use anyhow::{Result, bail};

use crate::config::{Config, Mode};

pub struct Reply {
    pub text: String,
    /// Key of the provider that answered; differs from the first choice after a fallback
    pub provider: String,
}

/// Send `system` and `user` to `provider` (a key in `config.providers`), then to
/// `config.general.fallback` in order, but only when a provider is unavailable
/// (network error, timeout, HTTP 429 or 5xx). A bad key or bad request is returned as is.
pub fn complete(
    _config: &Config,
    _provider: &str,
    _mode: Mode,
    _system: &str,
    _user: &str,
) -> Result<Reply> {
    bail!("not implemented")
}
