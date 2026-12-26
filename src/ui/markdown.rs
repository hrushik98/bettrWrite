//! The answer window, with just enough Markdown for what models usually write.

use eframe::egui::{
    CornerRadius, Event, FontFamily, FontId, Frame, Key, Label, Margin, RichText, TextFormat, Ui,
    Vec2, text::LayoutJob, vec2,
};

use super::{Response, theme, window};

const WIDTH: f32 = 700.0;

#[derive(Debug, PartialEq)]
enum Block<'a> {
    Heading(&'a str),
    Item {
        indent: usize,
        marker: &'a str,
        text: &'a str,
    },
    /// Fenced code, or a table, which only lines up in a monospace font
    Code(String),
    Rule,
    Line(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Style {
    Plain,
    Bold,
    Italic,
    Code,
}

pub struct Answer {
    title: String,
    text: String,
}

impl Answer {
    pub fn new(title: String, text: &str) -> Self {
        Self {
            title,
            text: window::displayable(text.trim_end()),
        }
    }

    pub fn handle(&self, event: &Event) -> Option<Response> {
        match window::pressed(event)? {
            (Key::Escape | Key::Enter, _) => Some(Response::Cancelled),
            _ => window::copy_shortcut(event),
        }
    }

    pub fn window_size(&self) -> Vec2 {
        vec2(WIDTH, window::text_height(&self.text) + 130.0)
    }

    pub fn ui(&self, ui: &mut Ui) -> Option<Response> {
        let mut response = None;
        let header = |ui: &mut Ui| {
            let title = RichText::new(&self.title).size(17.0).family(theme::bold());
            ui.add(Label::new(title).truncate());
        };
        let footer = |ui: &mut Ui| {
            if theme::button(ui, "Close", "Esc", true).clicked() {
                response = Some(Response::Cancelled);
            }
            if theme::button(ui, "Copy", window::COPY_KEYS, false).clicked() {
                response = Some(Response::Copy);
            }
        };
        window::text_window(ui, header, footer, |ui| {
            for block in blocks(&self.text) {
                show(ui, &block);
            }
        });
        response
    }
}

fn show(ui: &mut Ui, block: &Block) {
    let label = |ui: &mut Ui, job: LayoutJob| {
        ui.add(Label::new(job).selectable(true).wrap());
    };
    match block {
        Block::Heading(text) => {
            ui.add_space(6.0);
            label(ui, inline(text, theme::bold(), 17.0));
        }
        Block::Item {
            indent,
            marker,
            text,
        } => {
            let bullet = if marker.ends_with(['.', ')']) {
                format!("{marker} ")
            } else {
                "•  ".into()
            };
            let leading = 8.0 + 9.0 * *indent as f32;
            let font = FontId::proportional(theme::BODY);
            let width = ui.fonts_mut(|fonts| {
                fonts
                    .layout_no_wrap(bullet.clone(), font, theme::TEXT)
                    .size()
                    .x
            });
            let mut job = LayoutJob::default();
            job.append(
                &bullet,
                leading,
                format(Style::Plain, FontFamily::Proportional, theme::BODY),
            );
            // Whole points keep the wrapped rows sharp.
            job.sections[0].wrap_indent = (leading + width).round();
            append_inline(&mut job, text, FontFamily::Proportional, theme::BODY);
            label(ui, job);
        }
        Block::Code(code) => {
            Frame::new()
                .fill(theme::RAISED)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let code = RichText::new(code).monospace().color(theme::TEXT);
                    ui.add(Label::new(code).selectable(true).wrap());
                });
        }
        Block::Rule => {
            ui.separator();
        }
        Block::Line("") => ui.add_space(4.0),
        Block::Line(text) => label(ui, inline(text, FontFamily::Proportional, theme::BODY)),
    }
}

fn inline(text: &str, family: FontFamily, size: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    append_inline(&mut job, text, family, size);
    job
}

fn append_inline(job: &mut LayoutJob, text: &str, family: FontFamily, size: f32) {
    for (style, text) in spans(text) {
        job.append(text, 0.0, format(style, family.clone(), size));
    }
}

fn format(style: Style, family: FontFamily, size: f32) -> TextFormat {
    let base = TextFormat {
        font_id: FontId::new(size, family),
        color: theme::TEXT,
        line_height: Some(theme::LINE_HEIGHT.max(size * 1.45)),
        ..Default::default()
    };
    match style {
        Style::Plain => base,
        Style::Bold => TextFormat {
            font_id: FontId::new(size, theme::bold()),
            ..base
        },
        Style::Italic => TextFormat {
            italics: true,
            ..base
        },
        Style::Code => TextFormat {
            font_id: FontId::monospace(size * 0.9),
            background: theme::RAISED,
            ..base
        },
    }
}

fn blocks(text: &str) -> Vec<Block<'_>> {
    let mut blocks = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        let block = if let Some(fence) = ["```", "~~~"].iter().find(|f| trimmed.starts_with(**f)) {
            let code: Vec<&str> = lines
                .by_ref()
                .take_while(|line| line.trim() != *fence)
                .collect();
            Block::Code(code.join("\n"))
        } else if trimmed.starts_with('|') {
            let mut table = trimmed.to_owned();
            while let Some(row) = lines.next_if(|line| line.trim().starts_with('|')) {
                table.push('\n');
                table.push_str(row.trim());
            }
            Block::Code(table)
        } else if let Some(heading) = heading(trimmed) {
            Block::Heading(heading)
        } else if ["---", "***", "___"].contains(&trimmed) {
            Block::Rule
        } else if let Some((marker, text)) = list_item(trimmed) {
            let indent = line.len() - line.trim_start().len();
            Block::Item {
                indent: indent.min(12),
                marker,
                text,
            }
        } else {
            Block::Line(line.trim_end())
        };
        blocks.push(block);
    }
    blocks
}

fn heading(line: &str) -> Option<&str> {
    let text = line.trim_start_matches('#');
    let level = line.len() - text.len();
    ((1..=6).contains(&level) && text.starts_with(' '))
        .then(|| text.trim().trim_end_matches('#').trim_end())
}

fn list_item(line: &str) -> Option<(&str, &str)> {
    let (marker, text) = line.split_once(' ')?;
    let number = marker.strip_suffix(['.', ')']).unwrap_or_default();
    let is_number = (1..=3).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit());
    (is_number || ["-", "*", "+"].contains(&marker)).then(|| (marker, text.trim_start()))
}

/// Splits a line into styled parts. Markers without a partner, as in `2 * 3`, stay text.
fn spans(line: &str) -> Vec<(Style, &str)> {
    let mut spans = Vec::new();
    let mut plain_start = 0;
    let mut position = 0;
    while let Some(offset) = line[position..].find(['`', '*']) {
        let start = position + offset;
        let rest = &line[start..];
        let (marker, style) = if rest.starts_with('`') {
            ("`", Style::Code)
        } else if rest.starts_with("**") {
            ("**", Style::Bold)
        } else {
            ("*", Style::Italic)
        };
        let inner = &rest[marker.len()..];
        match inner.find(marker) {
            Some(end)
                if style == Style::Code && end > 0
                    || !inner[..end].is_empty() && inner[..end].trim() == &inner[..end] =>
            {
                if plain_start < start {
                    spans.push((Style::Plain, &line[plain_start..start]));
                }
                spans.push((style, &inner[..end]));
                position = start + marker.len() * 2 + end;
                plain_start = position;
            }
            _ => position = start + marker.len(),
        }
    }
    if plain_start < line.len() {
        spans.push((Style::Plain, &line[plain_start..]));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_styles() {
        use Style::*;
        assert_eq!(
            spans("Use **bold**, `a*b*c` and *this*."),
            [
                (Plain, "Use "),
                (Bold, "bold"),
                (Plain, ", "),
                (Code, "a*b*c"),
                (Plain, " and "),
                (Italic, "this"),
                (Plain, "."),
            ]
        );
        assert_eq!(spans("**తెలుగు** 👍"), [(Bold, "తెలుగు"), (Plain, " 👍")]);
        for plain in [
            "2 * 3 * 4",
            "a ** b",
            "****",
            "open **bold",
            "``",
            "*",
            "snake_case_name",
        ] {
            assert_eq!(spans(plain), [(Plain, plain)]);
        }
        assert_eq!(spans(""), []);
    }

    #[test]
    fn block_types() {
        let text = "# Title #\n\nText\n- one\n  * two\n12. three\n---\n```rust\nlet a = 1;\n\n# no\n```\n\
                    | a | b |\n|---|---|\n#hashtag\n-5 degrees\n2024. was";
        let item = |indent, marker, text| Block::Item {
            indent,
            marker,
            text,
        };
        assert_eq!(
            blocks(text),
            [
                Block::Heading("Title"),
                Block::Line(""),
                Block::Line("Text"),
                item(0, "-", "one"),
                item(2, "*", "two"),
                item(0, "12.", "three"),
                Block::Rule,
                Block::Code("let a = 1;\n\n# no".into()),
                Block::Code("| a | b |\n|---|---|".into()),
                Block::Line("#hashtag"),
                Block::Line("-5 degrees"),
                Block::Line("2024. was"),
            ]
        );
        assert_eq!(
            blocks("```\nnever closed"),
            [Block::Code("never closed".into())]
        );
        assert_eq!(blocks(""), []);
    }
}
