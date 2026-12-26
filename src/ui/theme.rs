//! Colours and shared widgets. winit doesn't report the desktop's light or dark preference on
//! Linux, so there is only a dark theme.

use eframe::egui::{
    Button, Color32, Context, CornerRadius, FontFamily, FontId, Response, RichText, Sense, Stroke,
    StrokeKind, TextStyle, Theme, Ui, Visuals, vec2,
};

pub const BACKGROUND: Color32 = Color32::from_rgb(0x1a, 0x1b, 0x20);
pub const RAISED: Color32 = Color32::from_rgb(0x26, 0x28, 0x30);
pub const HOVERED: Color32 = Color32::from_rgb(0x30, 0x33, 0x3d);
pub const BORDER: Color32 = Color32::from_rgb(0x3a, 0x3d, 0x48);
pub const TEXT: Color32 = Color32::from_rgb(0xe9, 0xea, 0xee);
pub const MUTED: Color32 = Color32::from_rgb(0xa0, 0xa4, 0xb2);
pub const ACCENT: Color32 = Color32::from_rgb(0x8f, 0xb4, 0xff);
pub const SELECTED: Color32 = Color32::from_rgb(0x2c, 0x3a, 0x5e);
pub const PRIMARY: Color32 = Color32::from_rgb(0x34, 0x5f, 0xc4);
pub const REMOVED: Color32 = Color32::from_rgb(0xff, 0xa3, 0xa3);
pub const REMOVED_BACKGROUND: Color32 = Color32::from_rgb(0x43, 0x20, 0x26);
pub const ADDED: Color32 = Color32::from_rgb(0x86, 0xe5, 0xa8);
pub const ADDED_BACKGROUND: Color32 = Color32::from_rgb(0x17, 0x3a, 0x28);

pub const BODY: f32 = 15.0;
pub const SMALL: f32 = 12.5;
pub const LINE_HEIGHT: f32 = 23.0;

pub fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn apply(ctx: &Context) {
    ctx.set_theme(Theme::Dark);
    ctx.all_styles_mut(|style| {
        for (text_style, size) in [
            (TextStyle::Body, BODY),
            (TextStyle::Button, 14.0),
            (TextStyle::Small, SMALL),
        ] {
            style
                .text_styles
                .insert(text_style, FontId::proportional(size));
        }
        style
            .text_styles
            .insert(TextStyle::Monospace, FontId::monospace(13.5));
        style.interaction.selectable_labels = false;
        style.spacing.item_spacing = vec2(8.0, 6.0);
        style.spacing.button_padding = vec2(12.0, 7.0);

        let mut visuals = Visuals::dark();
        visuals.panel_fill = BACKGROUND;
        visuals.weak_text_color = Some(MUTED);
        visuals.selection.bg_fill = PRIMARY;
        visuals.selection.stroke = Stroke::new(1.0, TEXT);
        visuals.text_cursor.stroke = Stroke::new(2.0, ACCENT);
        let widgets = &mut visuals.widgets;
        for (widget, fill, border) in [
            (&mut widgets.noninteractive, BACKGROUND, BORDER),
            (&mut widgets.inactive, RAISED, BORDER),
            (&mut widgets.hovered, HOVERED, MUTED),
            (&mut widgets.active, HOVERED, ACCENT),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, border);
            widget.fg_stroke = Stroke::new(1.0, TEXT);
            widget.corner_radius = CornerRadius::same(7);
            widget.expansion = 0.0;
        }
        // Scroll bars take their colours from here too, and the default is invisible on RAISED.
        widgets.inactive.bg_fill = BORDER;
        style.visuals = visuals;
    });
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).size(SMALL).color(MUTED)
}

/// Draws `ctrl+alt+e` as three key caps, in the direction of the layout.
pub fn keys(ui: &mut Ui, hotkey: &str) {
    const HEIGHT: f32 = 20.0;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let mut names: Vec<&str> = hotkey.split('+').map(str::trim).collect();
        if ui.layout().prefer_right_to_left() {
            names.reverse();
        }
        for name in names {
            let font = FontId::proportional(12.0);
            let text = ui.painter().layout_no_wrap(capitalized(name), font, MUTED);
            let size = vec2((text.size().x + 12.0).max(HEIGHT), HEIGHT);
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            let border = Stroke::new(1.0, BORDER);
            ui.painter()
                .rect(rect, 5, RAISED, border, StrokeKind::Inside);
            let position = rect.center() - text.size() / 2.0;
            ui.painter().galley(position, text, MUTED);
        }
    });
}

fn capitalized(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map_or(String::new(), |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

pub fn button(ui: &mut Ui, label: &str, shortcut: &str, primary: bool) -> Response {
    let (fill, shortcut_color) = if primary {
        (PRIMARY, TEXT)
    } else {
        (RAISED, MUTED)
    };
    ui.add(
        Button::new(RichText::new(label).color(TEXT))
            .shortcut_text(RichText::new(shortcut).size(SMALL).color(shortcut_color))
            .fill(fill),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_has_enough_contrast() {
        let luminance = |color: Color32| {
            let [r, g, b, _] = eframe::egui::Rgba::from(color).to_array();
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        for (text, background) in [
            (TEXT, BACKGROUND),
            (TEXT, HOVERED),
            (TEXT, SELECTED),
            (TEXT, PRIMARY),
            (MUTED, BACKGROUND),
            (MUTED, RAISED),
            (MUTED, SELECTED),
            (ACCENT, BACKGROUND),
            (REMOVED, REMOVED_BACKGROUND),
            (ADDED, ADDED_BACKGROUND),
        ] {
            let ratio = (luminance(text) + 0.05) / (luminance(background) + 0.05);
            assert!(ratio >= 4.5, "{text:?} on {background:?}: {ratio}");
        }
    }
}
