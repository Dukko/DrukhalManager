//! Selecting several mods in the load order, and the bar that changes them
//! all at once. A plain click selects one mod, Ctrl+click adds or removes
//! one, and Shift+click takes the range from the last clicked row. Rows in
//! both lists take part. With two or more selected a bar at the bottom
//! enables, disables, moves, categorises or collects them together; load
//! order changes go through `drukhal-core`, so each is one step to undo.

use drukhal_core::mods::smart_sort::Category;
use iced::widget::{button, column, container, row, space, text, tooltip};
use iced::{Element, Fill, keyboard};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{c, card, floating_bar, ghost, icon, icons, pill, surface};

/// What happened, for the app's status line: a message, and whether it's
/// an error. The same shape as the Mods view's notices.
pub type Notice = Option<(String, bool)>;

/// A notice, and the mod the details pane should show when the selection
/// has just become one mod again.
pub struct Effect {
    pub notice: Notice,
    pub focus: Option<usize>,
}

impl Effect {
    fn none() -> Self {
        Self { notice: None, focus: None }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    /// A row was clicked; the kind of selection comes from the modifiers
    /// the app last saw held down.
    Row(usize),
    /// Select every mod the current view, filter and search show.
    SelectShown,
    Enable(bool),
    Top(bool),
    /// A Smart Sort category key; empty lets Smart Sort decide again.
    Category(String),
    /// Add the selected mods to the named collection.
    AddTo(String),
    /// Open or close the bar's drop-up menu.
    Menu(bool),
    Clear,
}

pub struct State {
    /// Indices into the library's mods, sorted for a stable bar count.
    selected: Vec<usize>,
    /// Where a Shift+click starts its range.
    anchor: Option<usize>,
    modifiers: keyboard::Modifiers,
    menu: bool,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            selected: Vec::new(),
            anchor: None,
            modifiers: keyboard::Modifiers::NONE,
            menu: false,
        }
    }

    /// Tracks Ctrl and Shift from the app's keyboard subscription, since
    /// iced's button messages don't carry the modifiers held at the click.
    pub fn set_modifiers(&mut self, modifiers: keyboard::Modifiers) {
        self.modifiers = modifiers;
    }

    pub fn contains(&self, i: usize) -> bool {
        self.selected.contains(&i)
    }

    pub fn selected(&self) -> &[usize] {
        &self.selected
    }

    pub fn menu_open(&self) -> bool {
        self.menu
    }

    pub fn close_menu(&mut self) {
        self.menu = false;
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.menu = false;
    }

    /// Forgets mods that are no longer installed, and closes the bar when
    /// a reload leaves fewer than two.
    pub fn retain_valid(&mut self, len: usize) {
        self.selected.retain(|&i| i < len);
        if self.anchor.is_some_and(|a| a >= len) {
            self.anchor = None;
        }
        if self.selected.len() < 2 {
            self.menu = false;
        }
    }

    fn sole(&self) -> Option<usize> {
        self.selected.first().copied().filter(|_| self.selected.len() == 1)
    }

    /// Adds every row the current view lists, keeping anything already
    /// marked (as GTK's `select_all` on both lists does).
    fn select_shown(&mut self, shown: &[usize]) {
        for &i in shown {
            if !self.selected.contains(&i) {
                self.selected.push(i);
            }
        }
        self.selected.sort_unstable();
    }

    /// The click itself, kept separate from the library so the selection
    /// rules can be tested on their own. `shown` is the rows the current
    /// view lists, enabled ones in load order then disabled ones as listed.
    fn click(&mut self, i: usize, shown: &[usize]) {
        let modifiers = self.modifiers;
        if modifiers.control() || modifiers.command() {
            match self.selected.iter().position(|&s| s == i) {
                Some(at) => {
                    self.selected.remove(at);
                }
                None => {
                    self.selected.push(i);
                    self.selected.sort_unstable();
                }
            }
            self.anchor = Some(i);
        } else if modifiers.shift() {
            let anchor = self.anchor.unwrap_or(i);
            match (shown.iter().position(|&s| s == anchor), shown.iter().position(|&s| s == i)) {
                (Some(from), Some(to)) => {
                    let (from, to) = if from <= to { (from, to) } else { (to, from) };
                    self.selected = shown[from..=to].to_vec();
                }
                // A hidden or gone anchor: treat the click as a plain one.
                _ => self.selected = vec![i],
            }
            // The next Shift+click starts from where this one ended, as in
            // a file manager's list.
            self.anchor = Some(i);
        } else {
            self.selected = vec![i];
            self.anchor = Some(i);
        }
    }

    pub fn update(&mut self, library: &mut Library, message: Message, shown: &[usize]) -> Effect {
        match message {
            Message::Row(i) => {
                self.click(i, shown);
                Effect {
                    notice: None,
                    focus: self.sole(),
                }
            }
            Message::SelectShown => {
                self.select_shown(shown);
                Effect {
                    notice: None,
                    focus: self.sole(),
                }
            }
            Message::Clear => {
                self.clear();
                Effect::none()
            }
            Message::Menu(menu) => {
                self.menu = menu;
                Effect::none()
            }
            Message::Enable(on) => {
                let indices = self.selected.clone();
                let changed = indices.iter().filter(|&&i| library.state.enabled.contains(&i) != on).count();
                if !library.state.set_enabled_many(&indices, on) {
                    return Effect::none();
                }
                let mods = tnf!("{count} mod", "{count} mods", count = changed);
                let notice = if on {
                    tf!("Enabled {mods}", mods = &mods)
                } else {
                    tf!("Disabled {mods}", mods = &mods)
                };
                Effect {
                    notice: Some((notice, false)),
                    focus: None,
                }
            }
            Message::Top(to_top) => {
                let indices = self.selected.clone();
                let before = library.state.enabled.clone();
                if !library.state.move_many(&indices, to_top) || library.state.enabled == before {
                    return Effect::none();
                }
                let moved = indices.iter().filter(|&&i| library.state.enabled.contains(&i)).count();
                let mods = tnf!("{count} mod", "{count} mods", count = moved);
                let to = if to_top { t!("top") } else { t!("bottom") };
                let notice = library
                    .record_manual_placements(&indices)
                    .unwrap_or_else(|| (tf!("Moved {mods} to the {to}", mods = &mods, to = &to), false));
                Effect {
                    notice: Some(notice),
                    focus: None,
                }
            }
            Message::Category(key) => {
                let ids: Vec<String> = self.selected.iter().filter_map(|&i| library.state.mods.get(i)).map(|m| m.id.clone()).collect();
                let settings = &mut library.settings;
                for id in &ids {
                    settings.placed_below.remove(id);
                    if key.is_empty() {
                        settings.sort_categories.remove(id);
                    } else {
                        settings.sort_categories.insert(id.clone(), key.clone());
                    }
                }
                let notice = match library.save_settings() {
                    Err(error) => (error, true),
                    Ok(()) => match Category::from_key(&key) {
                        Some(category) => (
                            tnf!(
                                "Smart Sort will put {count} mod in {category}",
                                "Smart Sort will put {count} mods in {category}",
                                count = ids.len(),
                                category = category.title()
                            ),
                            false,
                        ),
                        None => (
                            tnf!(
                                "Smart Sort will choose where {count} mod goes",
                                "Smart Sort will choose where {count} mods go",
                                count = ids.len()
                            ),
                            false,
                        ),
                    },
                };
                Effect {
                    notice: Some(notice),
                    focus: None,
                }
            }
            Message::AddTo(name) => {
                let ids: Vec<String> = self.selected.iter().filter_map(|&i| library.state.mods.get(i)).map(|m| m.id.clone()).collect();
                let added = {
                    let Some(collection) = library.collections.get_mut(&name) else {
                        return Effect {
                            notice: Some((tf!("The “{name}” collection wasn't found", name = &name), true)),
                            focus: None,
                        };
                    };
                    let new: Vec<String> = ids.into_iter().filter(|id| !collection.mods.contains(id)).collect();
                    collection.mods.extend(new.iter().cloned());
                    new.len()
                };
                let notice = if added == 0 {
                    (tf!("“{name}” already has them", name = &name), false)
                } else {
                    match library.save_collections() {
                        Err(error) => (error, true),
                        Ok(()) => (
                            tnf!("Added {count} mod to “{name}”", "Added {count} mods to “{name}”", count = added, name = &name),
                            false,
                        ),
                    }
                };
                Effect {
                    notice: Some(notice),
                    focus: None,
                }
            }
        }
    }

    /// The bar, with its menu above it when open. Nothing at all while
    /// fewer than two mods are selected.
    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        if self.selected.len() < 2 {
            return space().height(0).into();
        }
        let count = tnf!("{count} selected", "{count} selected", count = self.selected.len());
        let action = |label: String, message: Message, primary: bool| {
            button(text(label).size(13).color(c(if primary { p.on_accent } else { p.on_window })))
                .padding([10, 18])
                .on_press(message)
                .style(move |_, s| {
                    if primary {
                        pill(p.accent, p.on_accent, s)
                    } else {
                        pill(p.secondary, p.on_window, s)
                    }
                })
        };
        let icon_button = |glyph: &'static [u8], tip: String, message: Message, on: bool| -> Element<'a, Message> {
            tooltip(
                button(icon(glyph, 18, p.on_window))
                    .padding([11, 11])
                    .on_press_maybe(on.then_some(message))
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
                container(text(tip).size(12))
                    .padding([6, 12])
                    .style(move |_| surface(p.container_high, p.on_window, 20.0)),
                tooltip::Position::Top,
            )
            .into()
        };
        let any_enabled = self.selected.iter().any(|&i| library.state.enabled.contains(&i));
        let more_open = self.menu;
        let more = tooltip(
            button(text("⋯").size(20).center().width(18))
                .padding([11, 11])
                .on_press(Message::Menu(!more_open))
                .style(move |_, s| {
                    if more_open {
                        pill(p.accent, p.on_accent, s)
                    } else {
                        pill(p.secondary, p.on_window, s)
                    }
                }),
            container(text(t!("Category and Collections")).size(12))
                .padding([6, 12])
                .style(move |_| surface(p.container_high, p.on_window, 20.0)),
            tooltip::Position::Top,
        );
        let clear = tooltip(
            button(text("✕").size(15).center().width(18))
                .padding([11, 11])
                .on_press(Message::Clear)
                .style(move |_, s| ghost(p.on_window, s)),
            container(text(t!("Clear the Selection")).size(12))
                .padding([6, 12])
                .style(move |_| surface(p.container_high, p.on_window, 20.0)),
            tooltip::Position::Top,
        );
        let bar = container(
            row![
                container(text(count).size(13)).padding([0, 8]),
                action(t!("Enable"), Message::Enable(true), true),
                action(t!("Disable"), Message::Enable(false), false),
                icon_button(icons::UP, t!("Move to Top"), Message::Top(true), any_enabled),
                icon_button(icons::DOWN_ARROW, t!("Move to Bottom"), Message::Top(false), any_enabled),
                more,
                clear,
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .padding([6, 12])
        .style(move |_| floating_bar(p));
        let bar = container(bar).width(Fill).center_x(Fill);
        if self.menu {
            column![self.menu(library, p), bar].spacing(8).into()
        } else {
            bar.into()
        }
    }

    /// The drop-up panel with the category and collection choices. Inline
    /// rather than a floating menu: it sits right above the bar it belongs
    /// to, and closes when the same button is pressed again or on Escape.
    fn menu<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let item = |label: String, message: Message| {
            button(text(label).size(13).width(Fill))
                .padding([7, 12])
                .on_press(message)
                .style(move |_, s| ghost(p.on_window, s))
        };
        let mut categories = column![
            text(t!("Category")).size(12).color(c(p.muted)),
            item(t!("Let Smart Sort Decide"), Message::Category(String::new()))
        ]
        .spacing(2);
        for category in Category::ALL {
            categories = categories.push(item(category.title(), Message::Category(category.key().to_owned())));
        }
        let active = library.collections.active.clone();
        let others: Vec<&str> = library.collections.list.iter().filter(|c| c.name != active).map(|c| c.name.as_str()).collect();
        let mut collections = column![text(t!("Add to Collection")).size(12).color(c(p.muted))].spacing(2);
        if others.is_empty() {
            collections = collections.push(
                button(text(t!("No Other Collections")).size(13).color(c(p.muted)))
                    .padding([7, 12])
                    .style(move |_, s| ghost(p.muted, s)),
            );
        } else {
            for name in others {
                collections = collections.push(item(name.to_owned(), Message::AddTo(name.to_owned())));
            }
        }
        container(row![categories.width(Fill), collections.width(Fill)].spacing(20))
            .padding([10, 14])
            .width(Fill)
            .style(move |_| card(p))
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_click_starts_a_new_selection() {
        let shown = [0, 1, 2, 5, 6];
        let mut s = State::new();
        s.click(1, &shown);
        s.click(5, &shown);
        assert_eq!(s.selected(), [5], "clicking again doesn't add to the selection");
        assert_eq!(s.sole(), Some(5));
    }

    #[test]
    fn ctrl_click_adds_and_removes() {
        let shown = [0, 1, 2, 5, 6];
        let mut s = State::new();
        s.modifiers = keyboard::Modifiers::CTRL;
        s.click(0, &shown);
        s.click(6, &shown);
        s.click(2, &shown);
        assert_eq!(s.selected(), [0, 2, 6]);
        assert_eq!(s.sole(), None);
        s.click(2, &shown);
        assert_eq!(s.selected(), [0, 6], "ctrl-click again takes it out");
    }

    #[test]
    fn shift_click_takes_a_range_across_both_lists() {
        let shown = [0, 1, 2, 5, 6];
        let mut s = State::new();
        s.click(1, &shown);
        s.modifiers = keyboard::Modifiers::SHIFT;
        s.click(5, &shown);
        assert_eq!(s.selected(), [1, 2, 5], "the range follows the shown rows, not the indices");
        s.click(0, &shown);
        assert_eq!(s.selected(), [0, 1, 2, 5], "the range now runs from the last clicked row");
    }

    #[test]
    fn select_shown_only_adds_what_the_view_lists() {
        let mut s = State::new();
        s.select_shown(&[0, 3]);
        s.select_shown(&[0, 3, 4]);
        assert_eq!(s.selected(), [0, 3, 4]);
        s.clear();
        assert!(s.selected().is_empty() && s.anchor.is_none() && !s.menu_open());
    }

    #[test]
    fn reloading_prunes_gone_mods_and_closes_the_bar() {
        let mut s = State::new();
        s.click(3, &[0, 1, 2, 3]);
        s.modifiers = keyboard::Modifiers::CTRL;
        s.click(1, &[0, 1, 2, 3]);
        s.menu = true;
        s.retain_valid(3);
        assert_eq!(s.selected(), [1]);
        assert!(!s.menu_open(), "one mod left: no bar and no menu");
    }
}
