//! System fonts, found with fontconfig's `fc-match`. Without it, eframe's own fonts are used.

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use eframe::egui::{
    FallbackRequest, FontData, FontDefinitions, FontFamily, FontInsert, FontProvider,
    has_emoji_presentation,
};

use super::theme;

/// Each lookup starts a process, so text full of unknown characters must not add up.
const MAX_LOOKUPS: usize = 32;

/// `fc-match` running in the background while the window is being created.
pub struct Search {
    regular: Option<Child>,
    bold: Option<Child>,
}

impl Search {
    pub fn start() -> Self {
        Self {
            regular: fc_match("sans"),
            bold: fc_match("sans:bold"),
        }
    }

    pub fn finish(self) -> FontDefinitions {
        let mut fonts = FontDefinitions::default();
        let mut regular = fonts.families[&FontFamily::Proportional].clone();
        // Hack has arrows and other symbols that many text fonts lack.
        regular.push("Hack".into());
        let mut bold = regular.clone();
        if let Some((_, data)) = self.regular.and_then(|child| load(child, false)) {
            fonts.font_data.insert("system".into(), Arc::new(data));
            regular.insert(0, "system".into());
            bold.insert(0, "system".into());
        }
        if let Some((_, data)) = self.bold.and_then(|child| load(child, true)) {
            fonts.font_data.insert("system-bold".into(), Arc::new(data));
            bold.insert(0, "system-bold".into());
        }
        fonts.families.insert(FontFamily::Proportional, regular);
        fonts.families.insert(theme::bold(), bold);
        fonts
    }
}

/// Finds a font for a script when a character of it is first shown.
#[derive(Default)]
pub struct Fallback {
    lookups: AtomicUsize,
}

impl FontProvider for Fallback {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        if self.lookups.fetch_add(1, Ordering::Relaxed) >= MAX_LOOKUPS {
            return None;
        }
        let character = request.cluster.chars().next()? as u32;
        let is_bold = *request.family == theme::bold();
        let style = if has_emoji_presentation(request.cluster) {
            "emoji"
        } else if is_bold {
            "sans:bold"
        } else {
            "sans"
        };
        let child = fc_match(&format!("{style}:charset={character:x}"))?;
        let (name, data) = load(child, is_bold)?;
        Some(FontInsert::new(&name, data, Vec::new()))
    }
}

fn fc_match(pattern: &str) -> Option<Child> {
    Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}", pattern])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

/// The font `fc-match` found, and a name that is unique to it.
fn load(fc_match: Child, bold: bool) -> Option<(String, FontData)> {
    let output = fc_match.wait_with_output().ok()?;
    let found = String::from_utf8(output.stdout).ok()?;
    let (file, index) = found.split_once('\n')?;
    let index: u32 = index.parse().ok()?;

    let bytes = std::fs::read(file).ok()?;
    // egui panics on formats it can't read, such as Type 1 and bitmap fonts.
    let supported: [&[u8]; 4] = [b"\0\x01\0\0", b"OTTO", b"true", b"ttcf"];
    if !supported.iter().any(|magic| bytes.starts_with(magic)) {
        return None;
    }

    let mut data = FontData::from_owned(bytes);
    // The upper half selects a named instance of a variable font, which egui doesn't know about.
    data.index = index & 0xffff;
    if bold {
        // Ignored by fonts that have no weight axis.
        data.tweak.coords.push(b"wght", 700.0);
    }
    Some((format!("{found} {bold}"), data))
}
