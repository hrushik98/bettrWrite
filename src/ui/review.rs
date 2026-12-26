//! The preview of a replacement.

use eframe::egui::{
    Align, CornerRadius, Event, FontFamily, FontId, Key, Label, Layout, Margin, RichText, Stroke,
    TextFormat, Ui, Vec2, text::LayoutJob, vec2,
};

use super::{Response, theme, window};
use crate::diff::{self, Change};

const WIDTH: f32 = 760.0;

/// Makes added and removed line breaks visible.
const LINE_BREAK_MARK: char = '↵';

pub struct Preview {
    text: LayoutJob,
    removed_words: usize,
    added_words: usize,
}

impl Preview {
    pub fn new(before: &str, after: &str) -> Self {
        let mut preview = Self {
            text: LayoutJob::default(),
            removed_words: 0,
            added_words: 0,
        };
        for (change, text) in diff::words(before, after) {
            let text = window::displayable(&text);
            let words = text.split_whitespace().count();
            let marked = || text.replace('\n', &format!("{LINE_BREAK_MARK}\n"));
            let text = match change {
                Change::Same => text,
                Change::Removed => {
                    preview.removed_words += words;
                    marked()
                }
                Change::Added => {
                    preview.added_words += words;
                    marked()
                }
            };
            let gap = if change == Change::Same { 0.0 } else { 1.0 };
            preview.text.append(&text, gap, format(change));
        }
        preview
    }

    pub fn handle(&self, event: &Event) -> Option<Response> {
        match window::pressed(event)? {
            (Key::Enter, _) => Some(Response::Accept),
            (Key::Escape, _) => Some(Response::Cancelled),
            _ => window::copy_shortcut(event),
        }
    }

    pub fn window_size(&self) -> Vec2 {
        vec2(WIDTH, window::text_height(&self.text.text) + 130.0)
    }

    /// Selected text as it was, without the marks added for display.
    pub fn without_marks(text: &str) -> String {
        text.replace(&format!("{LINE_BREAK_MARK}\n"), "\n")
    }

    pub fn ui(&self, ui: &mut Ui) -> Option<Response> {
        let mut response = None;
        let header = |ui: &mut Ui| {
            let title = if self.is_unchanged() {
                "Nothing to change"
            } else {
                "Replace the selected text?"
            };
            ui.label(RichText::new(title).size(17.0).family(theme::bold()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                for (change, words, sign) in [
                    (Change::Added, self.added_words, '+'),
                    (Change::Removed, self.removed_words, '−'),
                ] {
                    if words > 0 {
                        let count =
                            format!("{sign}{words} word{}", if words == 1 { "" } else { "s" });
                        let count = theme::muted(count);
                        ui.label(count.color(format(change).color));
                    }
                }
            });
        };
        let footer = |ui: &mut Ui| {
            if theme::button(ui, "Replace", "Enter", true).clicked() {
                response = Some(Response::Accept);
            }
            if theme::button(ui, "Keep original", "Esc", false).clicked() {
                response = Some(Response::Cancelled);
            }
            if theme::button(ui, "Copy", window::COPY_KEYS, false).clicked() {
                response = Some(Response::Copy);
            }
        };
        window::text_window(ui, header, footer, |ui| {
            ui.add(Label::new(self.text.clone()).selectable(true).wrap());
        });
        response
    }

    fn is_unchanged(&self) -> bool {
        self.text
            .sections
            .iter()
            .all(|section| section.format == format(Change::Same))
    }
}

fn format(change: Change) -> TextFormat {
    let base = TextFormat {
        font_id: FontId::new(theme::BODY, FontFamily::Proportional),
        color: theme::TEXT,
        line_height: Some(theme::LINE_HEIGHT),
        // Keeps the backgrounds of neighbouring words and lines apart.
        expand_bg: 0.0,
        background_margin: Margin::symmetric(if change == Change::Same { 0 } else { 2 }, 0),
        background_corner_radius: CornerRadius::same(3),
        ..Default::default()
    };
    match change {
        Change::Same => base,
        Change::Removed => TextFormat {
            color: theme::REMOVED,
            background: theme::REMOVED_BACKGROUND,
            strikethrough: Stroke::new(1.0, theme::REMOVED),
            ..base
        },
        Change::Added => TextFormat {
            color: theme::ADDED,
            background: theme::ADDED_BACKGROUND,
            ..base
        },
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::Modifiers;

    use super::*;

    #[test]
    fn keys() {
        let preview = Preview::new("a", "b");
        let press = |key, modifiers| preview.handle(&window::tests::key(key, modifiers));
        assert_eq!(press(Key::Enter, Modifiers::NONE), Some(Response::Accept));
        assert_eq!(
            press(Key::Escape, Modifiers::NONE),
            Some(Response::Cancelled)
        );
        let copy = Modifiers::CTRL | Modifiers::SHIFT;
        assert_eq!(press(Key::C, copy), Some(Response::Copy));
        assert_eq!(press(Key::C, Modifiers::CTRL), None);
        assert_eq!(press(Key::C, Modifiers::NONE), None);
    }

    #[test]
    fn changed_line_breaks_are_visible() {
        let preview = Preview::new("a\nb\r\nc", "a b\r\nc");
        assert_eq!(preview.text.text, "a↵\n b\nc");
        assert!(!preview.is_unchanged());
        assert_eq!(Preview::without_marks("a↵\n b\nc"), "a\n b\nc");
        assert!(Preview::new("a\nb", "a\nb").is_unchanged());
        assert!(Preview::new("", "").is_unchanged());
    }
}
