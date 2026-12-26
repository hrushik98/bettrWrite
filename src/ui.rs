//! Windows. winit allows one event loop per process, so each window runs in its own
//! `bettrwrite ui` child: a JSON `Request` on stdin, a JSON `Response` on stdout.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Request {
    /// Pick an action, or type a custom instruction
    Menu { items: Vec<MenuItem>, text: String },
    /// Show the changes and ask whether to replace
    Preview { before: String, after: String },
    /// Show an answer; nothing is replaced
    Show { title: String, text: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MenuItem {
    pub id: String,
    pub name: String,
    pub hotkey: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Response {
    /// Closed or Escape
    Cancelled,
    Action(String),
    Custom(String),
    Accept,
    /// The user wants the text on the clipboard instead
    Copy,
}

/// Show a window in a child process and wait for the answer.
pub fn ask(_request: &Request) -> Result<Response> {
    bail!("not implemented")
}

/// Entry point of the `bettrwrite ui` child.
pub fn child_main() -> Result<()> {
    bail!("not implemented")
}
