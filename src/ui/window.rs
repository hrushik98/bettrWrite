//! Creates the native window and connects it to one of the three views.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use eframe::egui::{
    Align, CentralPanel, Context, Event, Frame, FullOutput, IconData, Key, Layout, Margin,
    Modifiers, OutputCommand, Panel, RawInput, ScrollArea, Ui, ViewportBuilder, X11WindowType,
    vec2,
};
use eframe::{App, CreationContext, NativeOptions};
use x11rb::properties::{WmSizeHints, WmSizeHintsSpecification};
use x11rb::protocol::xproto::ConnectionExt;
use x11rb::rust_connection::RustConnection;

use super::markdown::Answer;
use super::menu::Menu;
use super::review::Preview;
use super::{Request, Response, fonts, respond, theme};
use crate::platform;

/// Not Ctrl+C, which copies the text selected in the window.
pub const COPY_KEYS: &str = "Ctrl+Shift+C";

enum View {
    Menu(Menu),
    Preview(Preview),
    Show(Answer),
}

struct Window {
    view: View,
    desktop: Desktop,
    focus: Focus,
    /// When this window got the keyboard, or the last key meant for another app
    quiet_since: Option<Instant>,
}

const STRAY_KEYS: Duration = Duration::from_millis(500);

/// Returns when the window was closed without an answer.
pub fn run(request: Request) -> Result<()> {
    let fonts = fonts::Search::start();
    let desktop = Desktop::probe();
    let view = match request {
        Request::Menu { items, text } => View::Menu(Menu::new(items, &text)),
        Request::Preview { before, after } => View::Preview(Preview::new(&before, &after)),
        Request::Show { title, text } => View::Show(Answer::new(title, &text)),
    };

    let builder = ViewportBuilder::default()
        .with_title("bettrWrite")
        .with_app_id("bettrwrite")
        .with_icon(IconData::default())
        .with_window_type(X11WindowType::Dialog);
    let viewport = match &view {
        View::Menu(menu) => builder
            .with_inner_size(menu.window_size())
            .with_resizable(false)
            .with_decorations(false)
            .with_transparent(desktop.composited),
        View::Preview(preview) => builder.with_inner_size(preview.window_size()),
        View::Show(answer) => builder.with_inner_size(answer.window_size()),
    };
    let options = NativeOptions {
        viewport,
        // Ctrl+C and Ctrl+V arrive as plain keys, see `translate_clipboard_keys`.
        clipboard_shortcuts: false,
        system_font_fallback: false,
        ..Default::default()
    };

    let create = move |cc: &CreationContext| {
        cc.egui_ctx.set_fonts(fonts.finish());
        cc.egui_ctx
            .add_font_provider(Arc::new(fonts::Fallback::default()));
        theme::apply(&cc.egui_ctx);
        if let Err(error) = desktop.center(cc) {
            eprintln!("Can't centre the window: {error:#}");
        }
        let window = Window {
            view,
            desktop,
            focus: Focus::default(),
            quiet_since: None,
        };
        Ok(Box::new(window) as Box<dyn App>)
    };
    eframe::run_native("bettrwrite", options, Box::new(create))
        .map_err(|error| anyhow!("Can't open a window: {error}"))
}

impl App for Window {
    /// Runs before egui sees the keys, which would otherwise use Escape, Tab and the arrows to
    /// move the focus between widgets.
    fn raw_input_hook(&mut self, ctx: &Context, input: &mut RawInput) {
        // The preview opens at a moment the user can't foresee, so keys belong to the app they
        // were typing in until there was a pause
        if matches!(self.view, View::Preview(_)) && input.focused {
            let is_key = |event: &Event| matches!(event, Event::Key { .. } | Event::Text(_));
            let quiet_since = *self.quiet_since.get_or_insert_with(Instant::now);
            if quiet_since.elapsed() < STRAY_KEYS {
                if input.events.iter().any(is_key) {
                    self.quiet_since = Some(Instant::now());
                }
                input.events.retain(|event| !is_key(event));
            }
        }
        let response = match &mut self.view {
            View::Menu(menu) => menu.handle(&mut input.events),
            View::Preview(preview) => {
                let focused = input.focused;
                let mut events = input.events.iter();
                events.find_map(|event| preview.handle(event, focused))
            }
            View::Show(answer) => input.events.iter().find_map(|e| answer.handle(e)),
        };
        if let Some(response) = response {
            respond(&response);
        }
        if matches!(&self.view, View::Menu(menu) if menu.has_postponed()) {
            ctx.request_repaint();
        }
        input
            .events
            .retain(|event| !matches!(event, Event::Key { key: Key::Tab, .. }));
        translate_clipboard_keys(&mut input.events);
    }

    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        if let View::Menu(_) = self.view {
            let focused = ctx.input(|input| input.viewport().focused);
            if self.focus.is_lost(focused == Some(true), Instant::now()) {
                respond(&Response::Cancelled);
            }
            if self.focus.lost_at.is_some() {
                ctx.request_repaint_after(Focus::GRACE);
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let response = match &mut self.view {
            View::Menu(menu) => menu.ui(ui, self.desktop.composited),
            View::Preview(preview) => preview.ui(ui),
            View::Show(answer) => answer.ui(ui),
        };
        if let Some(response) = response {
            respond(&response);
        }
    }

    fn output_hook(&mut self, _ctx: &Context, output: &mut FullOutput) {
        for command in &output.platform_output.commands {
            if let OutputCommand::CopyText(text) = command {
                let text = match self.view {
                    View::Preview(_) => Preview::without_marks(text),
                    _ => text.clone(),
                };
                let copied = platform::detect().and_then(|p| p.set_clipboard_text(&text));
                if let Err(error) = copied {
                    eprintln!("Can't copy the selected text: {error:#}");
                }
            }
        }
    }

    fn clear_color(&self, _visuals: &eframe::egui::Visuals) -> [f32; 4] {
        match self.view {
            View::Menu(_) if self.desktop.composited => [0.0; 4],
            _ => theme::BACKGROUND.to_normalized_gamma_f32(),
        }
    }
}

/// What has to be known before the window is created.
#[derive(Default)]
struct Desktop {
    /// Whether windows can be transparent, for the menu's round corners
    composited: bool,
    x11: Option<RustConnection>,
}

impl Desktop {
    fn probe() -> Self {
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty()) {
            return Self {
                composited: true,
                x11: None,
            };
        }
        Self::probe_x11().unwrap_or_default()
    }

    fn probe_x11() -> Result<Self> {
        let (connection, screen) = x11rb::connect(None).context("no X11 display")?;
        let compositor = connection
            .intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())?
            .reply()?
            .atom;
        let owner = connection.get_selection_owner(compositor)?.reply()?.owner;
        Ok(Self {
            composited: owner != x11rb::NONE,
            x11: Some(connection),
        })
    }

    /// Centre the window on the monitor with the pointer. Wayland leaves this to the compositor.
    fn center(&self, cc: &CreationContext) -> Result<()> {
        let (Some(connection), Some(window)) = (&self.x11, cc.winit_window()) else {
            return Ok(());
        };
        let id = u64::from(window.id()) as u32;
        let pointer = connection.query_pointer(id)?.reply()?;
        for monitor in window.available_monitors() {
            // Leave room for the title bar and panels, or the buttons end up off the screen
            let mut size = window.inner_size();
            let margin = (100.0 * window.scale_factor()) as u32;
            size.height = size
                .height
                .min(monitor.size().height.saturating_sub(margin));
            let mut position = monitor.position();
            let Some((x, y)) = centered(
                (pointer.root_x.into(), pointer.root_y.into()),
                (position.x, position.y),
                (monitor.size().width, monitor.size().height),
                (size.width, size.height),
            ) else {
                continue;
            };
            (position.x, position.y) = (x, y);
            if size != window.inner_size() {
                let _ = window.request_inner_size(size);
            }
            window.set_outer_position(position);
            // Without this hint, window managers choose a position themselves.
            let mut hints = WmSizeHints::get_normal_hints(connection, id)?
                .reply()?
                .unwrap_or_default();
            hints.position = Some((WmSizeHintsSpecification::ProgramSpecified, x, y));
            hints.set_normal_hints(connection, id)?.check()?;
            break;
        }
        Ok(())
    }
}

/// Where to put a window on a monitor, or `None` if the pointer is on another monitor.
fn centered(
    pointer: (i32, i32),
    monitor: (i32, i32),
    monitor_size: (u32, u32),
    window_size: (u32, u32),
) -> Option<(i32, i32)> {
    let center = |pointer: i32, start: i32, monitor_size: u32, window_size: u32| {
        let (monitor_size, window_size) = (monitor_size as i32, window_size as i32);
        (start..start + monitor_size)
            .contains(&pointer)
            .then(|| start + (monitor_size - window_size).max(0) / 2)
    };
    Some((
        center(pointer.0, monitor.0, monitor_size.0, window_size.0)?,
        center(pointer.1, monitor.1, monitor_size.1, window_size.1)?,
    ))
}

/// Notices when the menu was left for another window.
#[derive(Default)]
struct Focus {
    had_focus: bool,
    lost_at: Option<Instant>,
}

impl Focus {
    /// Another program's hotkey, such as a volume key, takes the focus for a moment on X11.
    const GRACE: Duration = Duration::from_millis(150);

    fn is_lost(&mut self, focused: bool, now: Instant) -> bool {
        if focused {
            self.had_focus = true;
            self.lost_at = None;
        } else if self.had_focus {
            return now - *self.lost_at.get_or_insert(now) >= Self::GRACE;
        }
        false
    }
}

/// eframe only has a clipboard with its `clipboard` feature, and that content is lost on X11
/// when the window closes. `platform` keeps it.
fn translate_clipboard_keys(events: &mut Vec<Event>) {
    events.retain_mut(|event| {
        let Some((key, modifiers)) = pressed(event) else {
            return true;
        };
        let replacement = match (key, modifiers.command_only()) {
            (Key::C, true) | (Key::Copy, _) => Event::Copy,
            (Key::X, true) | (Key::Cut, _) => Event::Cut,
            (Key::V, true) | (Key::Paste, _) => {
                match platform::detect().and_then(|platform| platform.clipboard_text()) {
                    Ok(Some(text)) => Event::Paste(text),
                    Ok(None) => return false,
                    Err(error) => {
                        eprintln!("Can't paste: {error:#}");
                        return false;
                    }
                }
            }
            _ => return true,
        };
        *event = replacement;
        true
    });
}

pub fn pressed(event: &Event) -> Option<(Key, Modifiers)> {
    match event {
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => Some((*key, *modifiers)),
        _ => None,
    }
}

pub fn copy_shortcut(event: &Event) -> Option<Response> {
    let (key, modifiers) = pressed(event)?;
    (key == Key::C && modifiers.ctrl && modifiers.shift).then_some(Response::Copy)
}

/// Carriage returns would be drawn as boxes.
pub fn displayable(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// A rough height, so that short texts get a small window. Longer ones scroll.
pub fn text_height(text: &str) -> f32 {
    const CHARS_PER_LINE: usize = 90;
    let lines: usize = text
        .split('\n')
        .map(|line| line.chars().count() / CHARS_PER_LINE + 1)
        .sum();
    (lines as f32 * theme::LINE_HEIGHT).clamp(100.0, 460.0)
}

/// A header, text that scrolls, and buttons.
pub fn text_window(
    ui: &mut Ui,
    header: impl FnOnce(&mut Ui),
    footer: impl FnOnce(&mut Ui),
    text: impl FnOnce(&mut Ui),
) {
    let margin = Margin::symmetric(20, 0);
    Panel::top("header")
        .exact_size(52.0)
        .show_separator_line(false)
        .frame(Frame::new().inner_margin(margin))
        .show(ui, |ui| {
            ui.with_layout(Layout::left_to_right(Align::Center), header)
        });
    Panel::bottom("footer")
        .exact_size(58.0)
        .frame(Frame::new().inner_margin(margin))
        .show(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), footer)
        });
    CentralPanel::no_frame().show(ui, |ui| {
        ScrollArea::vertical()
            .auto_shrink(false)
            .content_margin(Margin {
                left: 20,
                right: 20,
                top: 2,
                bottom: 14,
            })
            .show(ui, |ui| {
                scroll_with_keys(ui);
                text(ui);
            });
    });
}

fn scroll_with_keys(ui: &Ui) {
    let line = 2.0 * theme::LINE_HEIGHT;
    let page = ui.clip_rect().height() - line;
    let all = 1e9;
    let distance: f32 = ui.input(|input| {
        [
            (Key::ArrowDown, line),
            (Key::ArrowUp, -line),
            (Key::PageDown, page),
            (Key::Space, page),
            (Key::PageUp, -page),
            (Key::End, all),
            (Key::Home, -all),
        ]
        .into_iter()
        .filter(|(key, _)| input.key_pressed(*key))
        .map(|(_, distance)| distance)
        .sum()
    });
    if distance != 0.0 {
        ui.scroll_with_delta(vec2(0.0, -distance));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn opens_on_the_monitor_with_the_pointer() {
        let right_monitor = |pointer| centered(pointer, (1920, 200), (1000, 800), (600, 400));
        assert_eq!(right_monitor((1920, 999)), Some((2120, 400)));
        assert_eq!(right_monitor((1919, 500)), None);
        assert_eq!(right_monitor((2000, 1000)), None);
        let too_small = centered((5, 5), (0, 0), (300, 300), (600, 400));
        assert_eq!(too_small, Some((0, 0)));
    }

    #[test]
    fn focus_is_lost_only_after_it_was_gained_and_for_good() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut focus = Focus::default();
        assert!(!focus.is_lost(false, at(0)));
        assert!(!focus.is_lost(false, at(1000)));
        assert!(!focus.is_lost(true, at(1100)));
        assert!(!focus.is_lost(false, at(1200)));
        assert!(!focus.is_lost(true, at(1250)));
        assert!(!focus.is_lost(false, at(2000)));
        assert!(!focus.is_lost(false, at(2100)));
        assert!(focus.is_lost(false, at(2150)));
    }

    #[test]
    fn ctrl_c_copies_the_selection() {
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        let mut events = vec![
            key(Key::C, ctrl),
            key(Key::X, ctrl),
            key(Key::C, Modifiers::NONE),
            key(Key::C, ctrl_shift),
        ];
        translate_clipboard_keys(&mut events);
        assert_eq!(events[..2], [Event::Copy, Event::Cut]);
        assert_eq!(events[2..].len(), 2);
        assert!(matches!(events[2], Event::Key { .. }));
    }
}
