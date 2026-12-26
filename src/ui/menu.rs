//! The menu: filter the actions, or type an instruction.

use eframe::egui::{
    Align, CentralPanel, Color32, CornerRadius, CursorIcon, Event, FontId, Frame, Key, Label,
    Layout, Margin, Modifiers, Panel, RichText, ScrollArea, Sense, Stroke, TextEdit, Ui, UiBuilder,
    Vec2, vec2,
};

use super::{MenuItem, Response, theme, window};

const WIDTH: f32 = 580.0;
const FIELD_HEIGHT: f32 = 58.0;
const SNIPPET_HEIGHT: f32 = 34.0;
const ROW_HEIGHT: f32 = 38.0;
const FOOTER_HEIGHT: f32 = 42.0;
const MARGIN: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Row {
    Action(usize),
    /// Send the typed text as an instruction
    Custom,
}

pub struct Menu {
    items: Vec<MenuItem>,
    snippet: String,
    query: String,
    rows: Vec<Row>,
    selected: usize,
    scroll_to_selected: bool,
    /// Events that came together with typed text and depend on it, such as Enter
    postponed: Vec<Event>,
}

impl Menu {
    pub fn new(items: Vec<MenuItem>, text: &str) -> Self {
        let mut menu = Self {
            items,
            snippet: snippet(text),
            query: String::new(),
            rows: Vec::new(),
            selected: 0,
            scroll_to_selected: false,
            postponed: Vec::new(),
        };
        menu.filter();
        menu
    }

    /// The actions that contain every typed word, then the typed text itself.
    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        let matches = |item: &MenuItem| {
            let name = item.name.to_lowercase();
            query.split_whitespace().all(|word| name.contains(word))
        };
        self.rows = (0..self.items.len())
            .filter(|&index| matches(&self.items[index]))
            .map(Row::Action)
            .collect();
        if !query.trim().is_empty() {
            self.rows.push(Row::Custom);
        }
        self.selected = 0;
        self.scroll_to_selected = true;
    }

    fn response(&self, row: Row) -> Response {
        match row {
            Row::Action(index) => Response::Action(self.items[index].id.clone()),
            Row::Custom => Response::Custom(self.query.trim().into()),
        }
    }

    /// Takes the events the menu handles itself; the rest goes to the text field.
    pub fn handle(&mut self, events: &mut Vec<Event>) -> Option<Response> {
        events.splice(0..0, std::mem::take(&mut self.postponed));
        let mut typed = false;
        let mut index = 0;
        while index < events.len() {
            let event = &events[index];
            if is_for_menu(event) {
                if typed {
                    self.postponed = events.split_off(index);
                    break;
                }
                let (handled, response) = self.handle_event(event);
                if handled {
                    events.remove(index);
                    if response.is_some() {
                        return response;
                    }
                    continue;
                }
            }
            typed |= matches!(
                event,
                Event::Text(_) | Event::Paste(_) | Event::Ime(_) | Event::Key { pressed: true, .. }
            );
            index += 1;
        }
        None
    }

    /// Whether to call `handle` again after the text field has caught up.
    pub fn has_postponed(&self) -> bool {
        !self.postponed.is_empty()
    }

    fn handle_event(&mut self, event: &Event) -> (bool, Option<Response>) {
        if let Some(digit) = digit(event) {
            let row = self.rows.get(digit - 1);
            return (true, row.map(|&row| self.response(row)));
        }
        let mut response = None;
        match window::pressed(event) {
            Some((Key::ArrowDown, _)) => self.step(1),
            Some((Key::ArrowUp, _)) => self.step(-1),
            Some((Key::Tab, modifiers)) => self.step(if modifiers.shift { -1 } else { 1 }),
            Some((Key::Enter, modifiers)) => response = self.enter(modifiers),
            Some((Key::Escape, _)) => response = Some(Response::Cancelled),
            _ => return (false, None),
        }
        (true, response)
    }

    fn enter(&self, modifiers: Modifiers) -> Option<Response> {
        let row = if modifiers.ctrl && self.rows.last() == Some(&Row::Custom) {
            Row::Custom
        } else {
            *self.rows.get(self.selected)?
        };
        Some(self.response(row))
    }

    fn step(&mut self, step: isize) {
        if !self.rows.is_empty() {
            let count = self.rows.len() as isize;
            self.selected = (self.selected as isize + step).rem_euclid(count) as usize;
            self.scroll_to_selected = true;
        }
    }

    pub fn window_size(&self) -> Vec2 {
        let rows = self.items.len().clamp(3, 8) as f32;
        let height = FIELD_HEIGHT + SNIPPET_HEIGHT + rows * ROW_HEIGHT + FOOTER_HEIGHT;
        vec2(WIDTH, height + 2.0 * MARGIN)
    }

    pub fn ui(&mut self, ui: &mut Ui, rounded: bool) -> Option<Response> {
        let radius = if rounded { 12 } else { 0 };
        let card = Frame::new()
            .fill(theme::BACKGROUND)
            .stroke(Stroke::new(1.0, theme::BORDER))
            .corner_radius(radius);
        let mut response = None;
        CentralPanel::no_frame().frame(card).show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            Panel::top("field")
                .exact_size(FIELD_HEIGHT)
                .frame(Frame::new().inner_margin(Margin::symmetric(20, 0)))
                .show(ui, |ui| self.field(ui));
            Panel::bottom("footer")
                .exact_size(FOOTER_HEIGHT)
                .frame(Frame::new().inner_margin(Margin::symmetric(20, 0)))
                .show(ui, |ui| self.footer(ui));
            CentralPanel::no_frame()
                .frame(Frame::new().inner_margin(MARGIN))
                .show(ui, |ui| response = self.list(ui));
        });
        response
    }

    fn field(&mut self, ui: &mut Ui) {
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let hint = RichText::new("Search actions, or type what to do…").color(theme::MUTED);
            let field = ui.add(
                TextEdit::singleline(&mut self.query)
                    .hint_text(hint)
                    .font(FontId::proportional(19.0))
                    .text_color(theme::TEXT)
                    .frame(Frame::NONE)
                    .margin(Margin::ZERO)
                    .desired_width(f32::INFINITY),
            );
            field.request_focus();
            if field.changed() {
                self.filter();
            }
        });
    }

    fn list(&mut self, ui: &mut Ui) -> Option<Response> {
        let (rect, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), SNIPPET_HEIGHT - MARGIN),
            Sense::hover(),
        );
        let mut line = ui.new_child(
            UiBuilder::new()
                .max_rect(rect.shrink2(vec2(12.0, 0.0)))
                .layout(Layout::left_to_right(Align::Min)),
        );
        line.add(Label::new(theme::muted(&self.snippet)).truncate());

        if self.rows.is_empty() {
            ui.add_space(12.0);
            ui.vertical_centered(|ui| {
                ui.label(theme::muted(
                    "No actions are set up. Type what to do with the text.",
                ))
            });
        }

        let mut response = None;
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for index in 0..self.rows.len() {
                if self.row(ui, index) {
                    response = Some(self.response(self.rows[index]));
                }
            }
        });
        self.scroll_to_selected = false;
        response
    }

    /// Returns whether the row was clicked.
    fn row(&mut self, ui: &mut Ui, index: usize) -> bool {
        let row = self.rows[index];
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
        // Only a moving pointer selects, or one that happens to rest here would fight the keys.
        if response.hovered() && ui.input(|input| input.pointer.is_moving()) {
            self.selected = index;
        }
        let selected = self.selected == index;
        if selected && self.scroll_to_selected {
            ui.scroll_to_rect(rect, None);
        }
        if selected {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), theme::SELECTED);
        }

        let mut line = ui.new_child(
            UiBuilder::new()
                .max_rect(rect.shrink2(vec2(12.0, 0.0)))
                .layout(Layout::right_to_left(Align::Center)),
        );
        line.spacing_mut().item_spacing.x = 10.0;
        match row {
            Row::Action(item) => {
                if let Some(hotkey) = &self.items[item].hotkey {
                    theme::keys(&mut line, hotkey);
                }
            }
            Row::Custom => theme::keys(&mut line, "ctrl+enter"),
        }
        line.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let number = if index < 9 { index + 1 } else { 0 };
            let color = if number == 0 {
                Color32::TRANSPARENT
            } else {
                theme::MUTED
            };
            ui.label(theme::muted(number.to_string()).color(color));
            match row {
                Row::Action(item) => {
                    let name = RichText::new(&self.items[item].name).color(theme::TEXT);
                    ui.add(Label::new(name).truncate());
                }
                Row::Custom => {
                    ui.label(RichText::new("Tell the AI").color(theme::ACCENT));
                    let text = RichText::new(self.query.trim()).color(theme::TEXT);
                    ui.add(Label::new(text).truncate());
                }
            }
        });
        response.on_hover_cursor(CursorIcon::PointingHand).clicked()
    }

    fn footer(&self, ui: &mut Ui) {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(theme::muted("cancel"));
            theme::keys(ui, "esc");
            ui.add_space(6.0);
            ui.label(theme::muted("choose"));
            theme::keys(ui, "↓");
            theme::keys(ui, "↑");
            ui.add_space(6.0);
            ui.label(theme::muted("pick"));
            theme::keys(ui, "alt+1–9");
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let Some(row) = self.rows.get(self.selected) else {
                    return;
                };
                theme::keys(ui, "enter");
                let effect = match row {
                    Row::Action(index) => format!("run “{}”", self.items[*index].name),
                    Row::Custom => "send your instruction".into(),
                };
                ui.add(Label::new(theme::muted(effect).color(theme::TEXT)).truncate());
            });
        });
    }
}

fn is_for_menu(event: &Event) -> bool {
    use Key::{ArrowDown, ArrowUp, Enter, Escape, Tab};
    let key = window::pressed(event).map(|(key, _)| key);
    digit(event).is_some() || matches!(key, Some(ArrowDown | ArrowUp | Enter | Escape | Tab))
}

/// Alt+1 to Alt+9. A digit alone can be the start of an instruction, like "3 bullet points".
fn digit(event: &Event) -> Option<usize> {
    let (key, modifiers) = window::pressed(event)?;
    let digit = key.name().parse().ok()?;
    (modifiers.alt && (1..=9).contains(&digit)).then_some(digit)
}

/// The start of the text on one line.
fn snippet(text: &str) -> String {
    const MAX_CHARS: usize = 200;
    let mut line = String::new();
    let mut length = 0;
    for word in text.split_whitespace() {
        if !line.is_empty() {
            line.push(' ');
        }
        line.extend(word.chars().take(MAX_CHARS));
        length += word.chars().take(MAX_CHARS).count() + 1;
        if length > MAX_CHARS {
            break;
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(names: &[&str]) -> Menu {
        let items = names
            .iter()
            .map(|name| MenuItem {
                id: format!("id-{name}"),
                name: name.to_string(),
                hotkey: None,
            })
            .collect();
        Menu::new(items, "")
    }

    fn typed(menu: &mut Menu, query: &str) {
        menu.query = query.into();
        menu.filter();
    }

    fn press_with(menu: &mut Menu, key: Key, modifiers: Modifiers) -> Option<Response> {
        let mut events = vec![window::tests::key(key, modifiers)];
        let response = menu.handle(&mut events);
        assert!(events.is_empty(), "{key:?} must not reach the text field");
        response
    }

    fn press(menu: &mut Menu, key: Key) -> Option<Response> {
        press_with(menu, key, Modifiers::NONE)
    }

    fn action(name: &str) -> Option<Response> {
        Some(Response::Action(format!("id-{name}")))
    }

    #[test]
    fn filters_by_every_word_in_any_order() {
        let mut menu = menu(&["Fix grammar", "Make shorter", "Translate to తెలుగు"]);
        assert_eq!(menu.rows, [0, 1, 2].map(Row::Action));
        typed(&mut menu, "SHORT ma");
        assert_eq!(menu.rows, [Row::Action(1), Row::Custom]);
        typed(&mut menu, "తెలుగు");
        assert_eq!(menu.rows, [Row::Action(2), Row::Custom]);
        typed(&mut menu, "make it rhyme");
        assert_eq!(menu.rows, [Row::Custom]);
        typed(&mut menu, "  ");
        assert_eq!(menu.rows, [0, 1, 2].map(Row::Action));
    }

    #[test]
    fn enter_runs_the_match_or_the_instruction() {
        let mut menu = menu(&["Fix", "Shorten"]);
        assert_eq!(press(&mut menu, Key::Enter), action("Fix"));
        typed(&mut menu, "shorten");
        assert_eq!(press(&mut menu, Key::Enter), action("Shorten"));
        typed(&mut menu, " make it rhyme ");
        let custom = |text: &str| Some(Response::Custom(text.into()));
        assert_eq!(press(&mut menu, Key::Enter), custom("make it rhyme"));
    }

    #[test]
    fn an_instruction_that_matches_an_action_can_still_be_sent() {
        let mut menu = menu(&["Shorten"]);
        typed(&mut menu, "shorten");
        let custom = Some(Response::Custom("shorten".into()));
        assert_eq!(press_with(&mut menu, Key::Enter, Modifiers::CTRL), custom);
        press(&mut menu, Key::ArrowDown);
        assert_eq!(press(&mut menu, Key::Enter), custom);
    }

    #[test]
    fn arrows_wrap_around_and_typing_starts_over() {
        let mut menu = menu(&["a1", "a2", "a3"]);
        press(&mut menu, Key::ArrowUp);
        assert_eq!(press(&mut menu, Key::Enter), action("a3"));
        press(&mut menu, Key::ArrowDown);
        press(&mut menu, Key::ArrowDown);
        assert_eq!(press(&mut menu, Key::Enter), action("a2"));
        typed(&mut menu, "a");
        assert_eq!(press(&mut menu, Key::Enter), action("a1"));
    }

    #[test]
    fn digits_pick_only_with_alt() {
        let mut menu = menu(&["a", "b"]);
        assert_eq!(
            press_with(&mut menu, Key::Num2, Modifiers::ALT),
            action("b")
        );
        assert_eq!(press_with(&mut menu, Key::Num3, Modifiers::ALT), None);
        assert_eq!(press(&mut menu, Key::Num2), None);
        let mut events = vec![Event::Text("2".into())];
        assert_eq!(menu.handle(&mut events), None);
        assert_eq!(events, [Event::Text("2".into())], "typed into the field");
    }

    #[test]
    fn keys_wait_for_text_typed_just_before() {
        let mut menu = menu(&["Shorten"]);
        let enter = window::tests::key(Key::Enter, Modifiers::NONE);
        let mut events = vec![Event::Text("a".into()), Event::Text("1".into()), enter];
        assert_eq!(menu.handle(&mut events), None);
        assert_eq!(events, [Event::Text("a".into())]);

        typed(&mut menu, "a");
        events.clear();
        assert!(menu.has_postponed());
        assert_eq!(menu.handle(&mut events), None);
        assert_eq!(events, [Event::Text("1".into())]);

        typed(&mut menu, "a1");
        events.clear();
        let custom = Some(Response::Custom("a1".into()));
        assert_eq!(menu.handle(&mut events), custom);
    }

    #[test]
    fn works_without_actions() {
        let mut menu = menu(&[]);
        assert_eq!(press(&mut menu, Key::Enter), None);
        assert_eq!(press(&mut menu, Key::ArrowDown), None);
        assert_eq!(press(&mut menu, Key::Escape), Some(Response::Cancelled));
        typed(&mut menu, "rhyme");
        assert!(press(&mut menu, Key::Enter).is_some());
    }

    #[test]
    fn snippet_is_one_short_line() {
        assert_eq!(snippet("\n  one\n\ttwo  "), "one two");
        assert_eq!(snippet(""), "");
        assert!(snippet(&"తె".repeat(50_000)).chars().count() <= 200);
        assert!(snippet(&"ab ".repeat(50_000)).chars().count() < 210);
    }
}
