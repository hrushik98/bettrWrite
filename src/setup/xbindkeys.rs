//! Retires the version that was a shell script started by xbindkeys.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::process;
use crate::config;

const HEADER: &[u8] = b"# bettrWrite Shortcuts (Managed by installer)";

#[derive(Debug, PartialEq)]
pub struct Bindings {
    /// The file without our bindings
    pub text: Vec<u8>,
    pub removed: usize,
    pub left: usize,
}

/// Remove our bindings. This reads the file like xbindkeys does: a line with a quoted command,
/// then exactly one line with its keys. Any other line is ignored.
pub fn without_ours(text: &[u8], home: &Path) -> Bindings {
    let mut result = Bindings {
        text: Vec::new(),
        removed: 0,
        left: 0,
    };
    let mut lines = text.split_inclusive(|b| *b == b'\n').peekable();
    while let Some(line) = lines.next() {
        if let Some(command) = command(line) {
            if is_ours(command, home) {
                result.removed += 1;
                lines.next_if(|next| is_keys(next));
            } else {
                result.left += 1;
                result.text.extend(line);
                result.text.extend(lines.next().unwrap_or_default());
            }
        } else if line.trim_ascii() != HEADER {
            result.text.extend(line);
        }
    }
    result
}

fn command(line: &[u8]) -> Option<&[u8]> {
    let first = line.iter().position(|b| *b == b'"')?;
    let last = line.iter().rposition(|b| *b == b'"')?;
    let commented = line[..first].contains(&b'#');
    (first < last && !commented).then(|| &line[first + 1..last])
}

fn is_ours(command: &[u8], home: &Path) -> bool {
    [home.as_os_str().as_bytes(), b"~", b"$HOME", b"${HOME}"]
        .iter()
        .filter_map(|home| command.trim_ascii_start().strip_prefix(*home))
        .filter_map(|rest| rest.strip_prefix(b"/.config/bettrwrite/bettrwrite.sh"))
        .any(|rest| rest.first().is_none_or(u8::is_ascii_whitespace))
}

fn is_keys(line: &[u8]) -> bool {
    let line = line.trim_ascii();
    !line.is_empty() && !line.starts_with(b"#") && !line.contains(&b'"')
}

/// Remove our shortcuts from xbindkeys, and xbindkeys itself if we installed it and nothing else
/// uses it. Returns what was done.
pub fn retire(home: &Path) -> Result<Vec<String>> {
    let mut done = Vec::new();
    let file = home.join(".xbindkeysrc");
    let text = match fs::read(&file) {
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        result => result.with_context(|| format!("Can't read {}", file.display()))?,
    };
    let bindings = without_ours(&text, home);
    if bindings.text != text {
        let backup = unused_name(&file);
        fs::copy(&file, &backup).with_context(|| format!("Can't write {}", backup.display()))?;
        let mode = fs::metadata(&file)?.permissions().mode() & 0o777;
        config::write_atomic(&file, &bindings.text, mode)?;
        done.push(format!(
            "Removed the old bettrWrite shortcuts from {} (backup: {})",
            file.display(),
            backup.display()
        ));
    }

    // xbindkeys prefers this file, which our installer never touched
    let in_use = bindings.left > 0 || home.join(".xbindkeysrc.scm").exists();
    let autostart = home.join(".config/autostart/xbindkeys.desktop");
    if !in_use && is_our_autostart(&autostart) {
        fs::remove_file(&autostart)
            .with_context(|| format!("Can't remove {}", autostart.display()))?;
        done.push(format!("Removed {}", autostart.display()));
    }
    if bindings.removed > 0 {
        for process in process::xbindkeys(home) {
            if in_use {
                process.reload()?;
                done.push("Reloaded xbindkeys for your other shortcuts".into());
            } else {
                process.stop()?;
                done.push("Stopped xbindkeys, which has no shortcuts left".into());
            }
        }
    }
    Ok(done)
}

fn is_our_autostart(file: &Path) -> bool {
    fs::read_to_string(file).is_ok_and(|text| {
        text.lines()
            .any(|line| line.starts_with("Comment=") && line.contains("bettrWrite"))
    })
}

fn unused_name(file: &Path) -> PathBuf {
    let name = |suffix: String| {
        let mut name = file.as_os_str().to_owned();
        name.push(".bettrwrite-backup");
        name.push(suffix);
        PathBuf::from(name)
    };
    let mut backup = name(String::new());
    let mut number = 2;
    while fs::symlink_metadata(&backup).is_ok() {
        backup = name(format!("-{number}"));
        number += 1;
    }
    backup
}
