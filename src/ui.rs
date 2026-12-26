//! Windows. winit allows one event loop per process, so each window runs in its own
//! `bettrwrite ui` child: a JSON `Request` on stdin, a JSON `Response` on stdout.
//!
//! Stdin stays open while the window is shown. When it closes, the parent is gone and the
//! child exits too.

mod fonts;
mod markdown;
mod menu;
mod review;
mod theme;
mod window;

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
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
pub fn ask(request: &Request) -> Result<Response> {
    let program = std::env::current_exe().context("Can't find the bettrwrite program")?;
    ask_child(Command::new(program).arg("ui"), request)
}

fn ask_child(command: &mut Command, request: &Request) -> Result<Response> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Can't start the window process")?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");

    let (sender, errors) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line).into_owned();
            eprintln!("{line}");
            // Nobody listens any more once the window has answered.
            let _ = sender.send(line);
        }
    });

    let mut json = serde_json::to_string(request)?;
    json.push('\n');
    // A child that died early is reported below, with its own error message.
    let _ = stdin.write_all(json.as_bytes());

    // Reading up to the answer instead of to the end: a clipboard owner started from the
    // window inherits its output and outlives it.
    let response = BufReader::new(stdout)
        .split(b'\n')
        .map_while(Result::ok)
        .find_map(|line| serde_json::from_slice::<Response>(&line).ok());
    if response.is_some() {
        // The window has nothing left to do, and a stuck graphics driver must not keep it open.
        let _ = child.kill();
    }
    let status = child.wait().context("Can't wait for the window process")?;
    if let Some(response) = response {
        return Ok(response);
    }

    let mut message = Vec::new();
    while let Ok(line) = errors.recv_timeout(Duration::from_millis(500)) {
        message.push(line);
    }
    bail!("The window failed ({status}){}", error_summary(&message))
}

/// What the child wrote to stderr, short enough for a notification: its error message, or the
/// last lines if it crashed without one.
fn error_summary(lines: &[String]) -> String {
    let lines: Vec<&str> = lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && !line.starts_with("note: "))
        .collect();
    let start = lines
        .iter()
        .rposition(|line| line.starts_with("Error: ") || line.contains("panicked at"))
        .unwrap_or(lines.len().saturating_sub(3));
    let message = lines[start..].join(" ");
    match message.strip_prefix("Error: ").unwrap_or(&message) {
        "" => String::new(),
        message => format!(": {message}"),
    }
}

/// Entry point of the `bettrwrite ui` child.
pub fn child_main() -> Result<()> {
    let mut stdin = BufReader::new(std::io::stdin());
    let mut json = String::new();
    stdin.read_line(&mut json)?;
    let request = serde_json::from_str(&json).context("Invalid window request")?;

    std::thread::spawn(move || {
        let _ = stdin.read_to_end(&mut Vec::new());
        std::process::exit(1);
    });

    window::run(request)?;
    respond(&Response::Cancelled)
}

/// Exits at once, so that the window is gone and the focus is back when the parent goes on.
fn respond(response: &Response) -> ! {
    let json = serde_json::to_string(response).expect("a response is valid JSON");
    // The leading line break ends whatever a library printed before.
    println!("\n{json}");
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn ask_shell(script: &str) -> Result<Response> {
        let request = Request::Show {
            title: "t".into(),
            text: "x".repeat(200_000),
        };
        ask_child(Command::new("sh").args(["-c", script]), &request)
    }

    #[test]
    fn finds_the_answer_among_noise() {
        let response = ask_shell(r#"printf 'MESA: hi \377\n{"a":1}\n42\n\n{"Action":"fix"}\n'"#);
        assert_eq!(response.unwrap(), Response::Action("fix".into()));
    }

    #[test]
    fn does_not_wait_for_a_child_that_answered() {
        let start = Instant::now();
        let response = ask_shell(r#"head -n 1 >/dev/null; sleep 5 & echo '"Cancelled"'; sleep 5"#);
        assert_eq!(response.unwrap(), Response::Cancelled);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_failed_child_is_an_error() {
        let error = ask_shell("echo noise >&2; echo 'Error: no display' >&2; exit 1").unwrap_err();
        assert_eq!(
            error.to_string(),
            "The window failed (exit status: 1): no display"
        );
        let error = ask_shell("kill -SEGV $$").unwrap_err().to_string();
        assert!(error.contains("signal: 11"), "{error}");
        assert!(ask_shell("exit 0").is_err());
    }
}
