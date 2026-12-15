//! The Smart Sort sheet: previews the load order sorted into sections by
//! what each mod is, lets the user move a mod to another section, and
//! applies the order.

use std::collections::{BTreeMap, HashMap};

use drukhal_core::load_order_state::State;
use drukhal_core::merge::patch;
use drukhal_core::mods::Mod;
use drukhal_core::mods::smart_sort::{self, Category, Placement, Profile};
use drukhal_core::settings::Settings;
use iced::widget::{button, column, container, pick_list, row, scrollable, text};
use iced::{Element, Fill, Length};

use crate::palette::Palette;
use crate::style::{MONO, c, ghost, surface};

/// A section choice in a mod's picker: `None` follows the rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice(Option<Category>);

impl std::fmt::Display for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(category) => write!(f, "{}", category.title()),
            None => write!(f, "{}", t!("Automatic")),
        }
    }
}

/// The sections for a picker: automatic, then every section in order.
fn choices() -> Vec<Choice> {
    std::iter::once(Choice(None))
        .chain(Category::ALL.into_iter().map(|c| Choice(Some(c))))
        .collect()
}

/// The plan being previewed, and the choices that make it.
pub struct Draft {
    /// The load order the sheet opened on, by index into the mods.
    enabled: Vec<usize>,
    /// Each enabled mod's folders, read once when the sheet opened.
    profiles: HashMap<usize, Profile>,
    /// Mods the files say belong below another, from the last scan.
    below: HashMap<usize, usize>,
    /// Where the user put mods by hand, by mod id.
    placed_by_hand: BTreeMap<String, String>,
    /// Sections the user chose, by mod id.
    overrides: HashMap<String, Category>,
    placed: Vec<Placement>,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// Put the mod at an index into another section (`None`: automatic).
    Section(usize, Option<Category>),
    /// Forget where the user placed the mod at an index.
    Forget(usize),
}

impl Draft {
    pub fn new(state: &State, profiles: HashMap<usize, Profile>, below: HashMap<usize, usize>, settings: &Settings) -> Self {
        let overrides = settings
            .sort_categories
            .iter()
            .filter_map(|(id, key)| Some((id.clone(), Category::from_key(key)?)))
            .collect();
        let mut draft = Self {
            enabled: state.enabled.clone(),
            profiles,
            below,
            placed_by_hand: settings.placed_below.clone(),
            overrides,
            placed: Vec::new(),
        };
        draft.replan(&state.mods);
        draft
    }

    fn replan(&mut self, mods: &[Mod]) {
        let by_hand = by_hand_indexes(mods, &self.placed_by_hand);
        self.placed = smart_sort::plan(mods, &self.enabled, &self.profiles, &self.overrides, &patch::is_patch, &self.below, &by_hand);
    }

    pub fn apply(&mut self, mods: &[Mod], message: Message) {
        match message {
            Message::Section(index, category) => {
                if let Some(m) = mods.get(index) {
                    self.placed_by_hand.remove(&m.id);
                    match category {
                        Some(category) => drop(self.overrides.insert(m.id.clone(), category)),
                        None => drop(self.overrides.remove(&m.id)),
                    }
                }
            }
            Message::Forget(index) => {
                if let Some(m) = mods.get(index) {
                    self.placed_by_hand.remove(&m.id);
                }
            }
        }
        self.replan(mods);
    }

    /// The load order the sheet would make.
    pub fn order(&self) -> Vec<usize> {
        self.placed.iter().map(|p| p.index).collect()
    }

    pub fn overrides(&self) -> &HashMap<String, Category> {
        &self.overrides
    }

    pub fn placed_by_hand(&self) -> &BTreeMap<String, String> {
        &self.placed_by_hand
    }

    /// How many mods change place.
    pub fn moved(&self, state: &State) -> usize {
        self.order().iter().zip(&state.enabled).filter(|(a, b)| a != b).count()
    }

    pub fn view<'a>(&'a self, mods: &'a [Mod], state: &State, p: &'a Palette) -> Element<'a, Message> {
        let moved = self.moved(state);
        let intro = if moved == 0 {
            text(t!("Your load order already follows this order.")).size(13).color(c(p.muted))
        } else {
            text(tnf!(
                "Mods are grouped by what they change, the way the Stellaris community's load order guides suggest; {count} mod changes place. Sub-mods go directly below the mod they need, and every mod still loads after its dependencies. If a mod is in the wrong section, choose another for it; it's remembered.",
                "Mods are grouped by what they change, the way the Stellaris community's load order guides suggest; {count} mods change place. Sub-mods go directly below the mod they need, and every mod still loads after its dependencies. If a mod is in the wrong section, choose another for it; it's remembered.",
                count = moved
            ))
            .size(13)
            .color(c(p.muted))
        };
        let mut groups = column![intro].spacing(10).width(Fill);
        let mut position = 0;
        for members in self.placed.chunk_by(|a, b| a.category == b.category) {
            let category = members[0].category;
            groups = groups.push(
                column![
                    text(tf!("{category} · {count}", category = category.title(), count = members.len()))
                        .size(15)
                        .color(c(p.on_window)),
                    text(category.description()).size(12).color(c(p.muted)),
                ]
                .spacing(2)
                .padding([8, 4]),
            );
            for placement in members {
                position += 1;
                let m = &mods[placement.index];
                let was = self.enabled.iter().position(|&i| i == placement.index).map_or(0, |at| at + 1);
                let mut reason = placement.reason.clone();
                if was != position {
                    reason.push_str(&tf!(" · was {position}", position = was));
                }
                let chosen = self.overrides.get(&m.id).copied();
                let picker = pick_list(choices(), Some(Choice(chosen)), move |choice| Message::Section(placement.index, choice.0))
                    .text_size(12)
                    .padding([4, 8])
                    .width(Length::Fixed(190.0));
                let mut suffixes = row![].spacing(6).align_y(iced::Center);
                if self.placed_by_hand.contains_key(&m.id) {
                    suffixes = suffixes.push(
                        button(text(t!("Forget")).size(11))
                            .padding([4, 8])
                            .on_press(Message::Forget(placement.index))
                            .style(move |_, s| ghost(p.muted, s)),
                    );
                }
                suffixes = suffixes.push(picker);
                groups = groups.push(
                    container(
                        row![
                            text(position.to_string()).font(MONO).size(12).color(c(p.muted)).width(28),
                            column![text(m.descriptor.name.trim()).size(14), text(reason).size(11).color(c(p.muted))].width(Fill),
                            suffixes,
                        ]
                        .spacing(10)
                        .align_y(iced::Center),
                    )
                    .padding([6, 10])
                    .width(Fill)
                    .style(move |_| surface(p.container, p.on_window, 28.0)),
                );
            }
        }
        scrollable(groups).height(Fill).into()
    }
}

/// `placed_below` (ids) as indexes into `mods` (`None`: pinned at the top),
/// skipping pairs where a referenced mod is missing.
pub fn by_hand_indexes(mods: &[Mod], placed_below: &BTreeMap<String, String>) -> HashMap<usize, Option<usize>> {
    let index = |id: &str| mods.iter().position(|m| m.id == id);
    placed_below
        .iter()
        .filter_map(|(id, above)| {
            let i = index(id)?;
            let parent = if above == smart_sort::TOP { None } else { Some(index(above)?) };
            Some((i, parent))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use drukhal_core::mods::{Descriptor, Source};

    use super::*;

    fn mod_item(name: &str) -> Mod {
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
    fn by_hand_indexes_maps_top_and_relative_ids() {
        let mods = vec![mod_item("alpha"), mod_item("beta"), mod_item("gamma")];
        let placed = [
            ("mod/alpha.mod".to_owned(), smart_sort::TOP.to_owned()),
            ("mod/gamma.mod".to_owned(), "mod/beta.mod".to_owned()),
            ("mod/beta.mod".to_owned(), "mod/missing.mod".to_owned()),
            ("mod/gone.mod".to_owned(), smart_sort::TOP.to_owned()),
        ]
        .into_iter()
        .collect();

        let mapped = by_hand_indexes(&mods, &placed);

        assert_eq!(mapped, [(0, None), (2, Some(1))].into_iter().collect());
    }
}
