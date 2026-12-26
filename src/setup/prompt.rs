//! Questions in the terminal. Without a terminal, every question gets its default answer.

use std::io::{BufRead, Read, Write, stdin, stdout};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};

pub struct Prompt {
    pub interactive: bool,
}

impl Prompt {
    pub fn ask(&self, question: &str, default: &str) -> Result<String> {
        if !self.interactive {
            return Ok(default.to_owned());
        }
        print!("{question} [{default}]: ");
        let answer = read_line()?;
        Ok(if answer.is_empty() {
            default.to_owned()
        } else {
            answer
        })
    }

    pub fn confirm(&self, question: &str, default: bool) -> Result<bool> {
        if !self.interactive {
            return Ok(default);
        }
        loop {
            print!("{question} [{}]: ", if default { "Y/n" } else { "y/N" });
            match read_line()?.to_lowercase().as_str() {
                "" => return Ok(default),
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => println!("Please answer y or n."),
            }
        }
    }

    /// Read a line without showing it. Only call this when `interactive`.
    pub fn secret(&self, question: &str) -> Result<String> {
        print!("{question}: ");
        stdout().flush()?;
        let hidden = HiddenInput::start()?;
        let line = read_hidden_line(&mut stdin().lock());
        drop(hidden);
        println!();
        line
    }
}

fn read_line() -> Result<String> {
    stdout().flush()?;
    let mut line = String::new();
    let count = stdin().lock().read_line(&mut line)?;
    ensure!(count > 0, "Cancelled");
    Ok(line.trim().to_owned())
}

/// Turns off echo until dropped. Ctrl+C is read as a character meanwhile, because as a signal it
/// would end the program before the terminal is restored.
struct HiddenInput {
    saved: String,
}

impl HiddenInput {
    fn start() -> Result<Self> {
        let saved = stty(&["-g"])?;
        let hidden = Self {
            saved: saved.trim().to_owned(),
        };
        stty(&["-echo", "-icanon", "-isig", "min", "1", "time", "0"])?;
        Ok(hidden)
    }
}

impl Drop for HiddenInput {
    fn drop(&mut self) {
        let _ = stty(&[&self.saved]);
    }
}

fn stty(args: &[&str]) -> Result<String> {
    let output = Command::new("stty")
        .args(args)
        .stdin(Stdio::inherit())
        .output()
        .context("Can't hide the input: `stty` is missing")?;
    ensure!(
        output.status.success(),
        "Can't hide the input: `stty` failed. Use --api-key-stdin instead."
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn read_hidden_line(input: &mut impl Read) -> Result<String> {
    const CTRL_C: u8 = 3;
    const CTRL_D: u8 = 4;
    const BACKSPACE: u8 = 8;
    const CTRL_U: u8 = 21;
    const DELETE: u8 = 127;

    let mut line = Vec::new();
    let mut byte = [0];
    loop {
        let count = input.read(&mut byte)?;
        match byte[0] {
            _ if count == 0 => bail!("Cancelled"),
            CTRL_C | CTRL_D => bail!("Cancelled"),
            b'\n' | b'\r' => break,
            BACKSPACE | DELETE => {
                line.pop();
            }
            CTRL_U => line.clear(),
            other => line.push(other),
        }
    }
    Ok(String::from_utf8_lossy(&line).trim().to_owned())
}
