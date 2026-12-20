//! After a game update: which enabled mods haven't caught up, with a way
//! to set them aside until they do.

use drukhal_core::load_order_state::State as LoadOrder;
use drukhal_core::mods::collections::Collections;
use drukhal_core::mods::game_update::{self, Outdated};
use drukhal_core::paradox::workshop;
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text};
use iced::{Background, Color, Element, Fill, Shadow, Vector};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{c, ghost, icon, icons, pill, surface};

/// What happened, for the app's status line.
pub type Notice = Option<(String, bool)>;

struct Row {
    index: usize,
    name: String,
    supported: String,
    updated_since: bool,
    workshop: Option<u64>,
}

struct Sheet {
    after_update: bool,
    short: String,
    rows: Vec<Row>,
    stale_merges: usize,
}

#[derive(Default)]
pub struct State {
    sheet: Option<Sheet>,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// `after_update` words the sheet for a game that was just updated.
    Open {
        after_update: bool,
    },
    Keep,
    Disable,
    MarkFine(usize),
    MarkAllFine,
    Workshop(u64),
}

impl State {
    /// Whether the sheet is open.
    pub fn is_open(&self) -> bool {
        self.sheet.is_some()
    }

    /// Closes the sheet, for Escape. Returns whether it was open.
    pub fn escape(&mut self) -> bool {
        self.sheet.take().is_some()
    }

    /// Notices a new game version since the last run, remembers it, and
    /// shows the mods that don't support it yet, if it was an update.
    pub fn startup(&mut self, library: &mut Library) -> Notice {
        let found = game_update::noticed(library.settings.last_game_version.as_deref(), library.game_version())?;
        library.settings.last_game_version = Some(found.remember);
        let saved = library.save_settings().err().map(|e| (e, true));
        if found.update {
            self.open(library, true);
        }
        saved
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> Notice {
        match message {
            Message::Open { after_update } => self.open(library, after_update),
            Message::Keep => {
                self.sheet = None;
                None
            }
            Message::Disable => {
                let sheet = self.sheet.take()?;
                let indices: Vec<usize> = sheet.rows.iter().map(|r| r.index).collect();
                Some(match disable(library, &indices, &sheet.short) {
                    Ok(done) => (done, false),
                    Err(e) => (e, true),
                })
            }
            Message::MarkFine(index) => {
                let version = library.game_version()?.to_owned();
                let (id, name) = {
                    let m = library.state.mods.get(index)?;
                    (m.id.clone(), library.display_name(index).to_owned())
                };
                library.settings.set_fine_for(&id, &version, true);
                if let Err(e) = library.save_settings() {
                    return Some((e, true));
                }
                let short = format!("v{}", game_update::major_minor(&version));
                if let Some(sheet) = &mut self.sheet {
                    sheet.rows.retain(|r| r.index != index);
                    if sheet.rows.is_empty() {
                        self.sheet = None;
                    }
                }
                Some((tf!("Marked “{name}” as fine for {version}", name = name, version = short), false))
            }
            Message::MarkAllFine => {
                let version = library.game_version()?.to_owned();
                let sheet = self.sheet.take()?;
                let count = sheet.rows.len();
                for r in &sheet.rows {
                    if let Some(m) = library.state.mods.get(r.index) {
                        library.settings.set_fine_for(&m.id, &version, true);
                    }
                }
                if let Err(e) = library.save_settings() {
                    return Some((e, true));
                }
                Some((
                    tnf!(
                        "Marked {count} mod as fine for {version}",
                        "Marked {count} mods as fine for {version}",
                        count = count,
                        version = &sheet.short
                    ),
                    false,
                ))
            }
            Message::Workshop(id) => drukhal_core::platform::open(&workshop::page_url(id))
                .err()
                .map(|e| (tf!("Could not open the Workshop page: {error}", error = e), true)),
        }
    }

    fn open(&mut self, library: &Library, after_update: bool) -> Notice {
        let game = library.game.as_ref()?;
        let Some(version) = game.version.clone() else {
            return Some((t!("The game's version couldn't be read"), true));
        };
        // When Steam last updated the game.
        let game_updated = std::fs::metadata(&game.exe).and_then(|m| m.modified()).ok();
        let outdated: Vec<Outdated> = game_update::outdated(&library.state.mods, &library.state.enabled, &version, game_updated)
            .into_iter()
            .filter(|o| library.state.mods.get(o.index).is_none_or(|m| !library.settings.is_fine_for(&m.id, &version)))
            .collect();
        let short = format!("v{}", game_update::major_minor(&version));
        if outdated.is_empty() {
            return (!after_update).then(|| (tf!("Every enabled mod supports Stellaris {version}", version = &short), false));
        }
        let rows = outdated.iter().map(|o| row_of(library, o)).collect();
        let stale_merges = library.stale.iter().filter(|s| s.base_game).count();
        self.sheet = Some(Sheet {
            after_update,
            short,
            rows,
            stale_merges,
        });
        None
    }

    pub fn overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.sheet.as_ref()?;
        let mut body = tnf!(
            "{count} enabled mod doesn't say it supports Stellaris {version} yet. Mods often still work, but some break saves or crash the game until their authors update them.",
            "{count} enabled mods don't say they support Stellaris {version} yet. Mods often still work, but some break saves or crash the game until their authors update them.",
            count = sheet.rows.len(),
            version = &sheet.short
        );
        if sheet.stale_merges > 0 {
            body.push_str(&tnf!(
                " The update also changed files behind {count} merge in the merged patch; they're listed on the Conflicts page.",
                " The update also changed files behind {count} merges in the merged patch; they're listed on the Conflicts page.",
                count = sheet.stale_merges
            ));
        }
        body.push_str(&t!(
            "\n\nTo keep playing as before, you can roll the game back in Steam: Stellaris › Properties › Betas lists the previous versions."
        ));
        let title = if sheet.after_update {
            tf!("Stellaris Updated to {version}", version = &sheet.short)
        } else {
            tf!("Mods Not Updated for {version}", version = &sheet.short)
        };
        let list = column(sheet.rows.iter().map(|r| {
            let mut subtitle = tf!("Supports {version}", version = &r.supported);
            if r.updated_since {
                subtitle.push_str(&t!(" · Updated since the game was"));
            }
            let open: Element<'a, Message> = match r.workshop {
                Some(id) => button(icon(icons::LINK, 16, p.on_window))
                    .padding([6, 8])
                    .on_press(Message::Workshop(id))
                    .style(move |_, s| ghost(p.on_window, s))
                    .into(),
                None => space().into(),
            };
            let fine = button(text(t!("Mark Fine")).size(12))
                .padding([5, 10])
                .on_press(Message::MarkFine(r.index))
                .style(move |_, s| pill(p.secondary, p.on_window, s));
            container(
                row![
                    column![text(r.name.as_str()).size(14), text(subtitle).size(12).color(c(p.muted))]
                        .spacing(2)
                        .width(Fill),
                    fine,
                    open
                ]
                .spacing(8)
                .align_y(iced::Center),
            )
            .padding([8, 12])
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, crate::style::RADIUS_SM))
            .into()
        }))
        .spacing(4);
        let actions = row![
            button(text(t!("Mark All Fine")).size(13))
                .padding([10, 14])
                .on_press(Message::MarkAllFine)
                .style(move |_, s| pill(p.secondary, p.on_window, s)),
            space().width(Fill),
            button(text(t!("Keep Them Enabled")).size(14))
                .padding([10, 18])
                .on_press(Message::Keep)
                .style(move |_, s| ghost(p.on_window, s)),
            button(text(t!("Disable Them for Now")).size(14).color(c(p.on_accent)))
                .padding([10, 18])
                .on_press(Message::Disable)
                .style(move |_, s| pill(p.accent, p.on_accent, s)),
        ]
        .spacing(8);
        let card = container(
            column![
                text(title).size(21),
                text(body).size(13),
                scrollable(list).height(iced::Length::Shrink),
                actions
            ]
            .spacing(14),
        )
        .padding(24)
        .width(640)
        .max_height(660)
        .style(move |_| container::Style {
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                offset: Vector::new(0.0, 12.0),
                blur_radius: 40.0,
            },
            ..surface(p.container_high, p.on_window, 28.0)
        });
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
            ..Default::default()
        }))
        .on_press(Message::Keep);
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }
}

fn row_of(library: &Library, o: &Outdated) -> Row {
    Row {
        index: o.index,
        name: library.display_name(o.index).to_owned(),
        supported: o.supported.clone(),
        updated_since: o.updated_since,
        workshop: library.mod_at(o.index).descriptor.remote_file_id,
    }
}

/// Adds a collection holding the current load order, and returns its name.
fn keep_order(state: &LoadOrder, collections: &mut Collections, short: &str) -> String {
    collections.add(&tf!("Before Stellaris {version}", version = short), state.enabled_ids())
}

/// Takes `indices` out of the load order, leaving the rest as it was.
fn take_out(state: &mut LoadOrder, indices: &[usize]) {
    let order: Vec<usize> = state.enabled.iter().copied().filter(|i| !indices.contains(i)).collect();
    state.reorder(order);
}

/// Saves a collection of the full load order, and only then disables
/// `indices` and saves that. Each failure says what was and wasn't done.
fn disable(library: &mut Library, indices: &[usize], short: &str) -> Result<String, String> {
    let kept = keep_order(&library.state, &mut library.collections, short);
    if let Err(e) = library.save_collections() {
        library.collections.remove(&kept);
        return Err(tf!(
            "Could not save the collection “{name}”, so no mod was disabled: {error}",
            name = kept,
            error = e
        ));
    }
    take_out(&mut library.state, indices);
    let saved = library.save();
    library.recheck();
    match saved {
        Ok(_) => Ok(tnf!(
            "Disabled {count} mod; “{name}” has the full load order",
            "Disabled {count} mods; “{name}” has the full load order",
            count = indices.len(),
            name = kept
        )),
        Err(e) => Err(tf!(
            "“{name}” has the full load order, but the load order without the outdated mods couldn't be saved: {error}. They're off here until you save.",
            name = kept,
            error = e
        )),
    }
}

#[cfg(test)]
mod tests {
    use drukhal_core::mods::{Descriptor, Mod, Source};

    use super::*;

    fn local(name: &str) -> Mod {
        Mod {
            id: format!("mod/{name}.mod"),
            descriptor: Descriptor {
                name: name.into(),
                ..Default::default()
            },
            content: None,
            source: Source::Local,
            load_position: None,
            error: None,
            steam: None,
            requires: Vec::new(),
        }
    }

    #[test]
    fn disabling_keeps_the_full_load_order_in_a_collection_named_for_the_old_version() {
        let mut state = LoadOrder::new(vec![local("a"), local("b"), local("c")]);
        state.set_enabled_ids(&["mod/a.mod".to_owned(), "mod/b.mod".to_owned(), "mod/c.mod".to_owned()]);
        let mut collections = Collections::starting_with(state.enabled_ids());

        let kept = keep_order(&state, &mut collections, "v4.1");
        take_out(&mut state, &[1]);

        assert_eq!(kept, "Before Stellaris v4.1");
        assert_eq!(collections.get("Before Stellaris v4.1").unwrap().mods, ["mod/a.mod", "mod/b.mod", "mod/c.mod"]);
        assert_eq!(state.enabled_ids(), ["mod/a.mod", "mod/c.mod"]);
        assert!(state.dirty);
    }

    #[test]
    fn a_second_set_aside_for_the_same_version_gets_its_own_collection() {
        let mut state = LoadOrder::new(vec![local("a"), local("b")]);
        state.set_enabled_ids(&["mod/a.mod".to_owned(), "mod/b.mod".to_owned()]);
        let mut collections = Collections::starting_with(state.enabled_ids());
        keep_order(&state, &mut collections, "v4.1");
        take_out(&mut state, &[0]);

        let second = keep_order(&state, &mut collections, "v4.1");

        assert_ne!(second, "Before Stellaris v4.1");
        assert_eq!(collections.get("Before Stellaris v4.1").unwrap().mods, ["mod/a.mod", "mod/b.mod"]);
    }
}
