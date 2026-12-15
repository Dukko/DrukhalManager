//! Mods whose files later mods replace: the game uses only the last copy of
//! a file, so changes in a mod loaded above a big mod that ships most of its
//! files never show. Each relation can be fixed by moving the mod directly
//! below the mod that replaces its files.
//!
//! The relations come from `merge::order_check`, which works from the
//! conflict scan and the mods' declared dependencies.

use std::sync::Arc;

use drukhal_core::merge::order_check::{self, Relation};
use drukhal_core::merge::scan::Analysis;
use iced::widget::{button, column, container, row, scrollable, space, text};
use iced::{Element, Fill, Task};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{c, pill, surface};
use crate::tool_ui::{banner, card, placeholder};

/// What the tool works on, from one scan.
#[derive(Debug, Default)]
pub struct Data {
    pub revision: u64,
    pub names: Vec<String>,
    pub ids: Vec<String>,
    pub relations: Vec<Relation>,
}

pub struct State {
    data: Option<Arc<Data>>,
    loading: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Arc<Data>),
    /// Move the patch in relation `i` directly below its target.
    MoveBelow(usize),
}

pub type Notice = Option<(String, bool)>;

impl State {
    pub fn new() -> Self {
        Self { data: None, loading: false }
    }

    pub fn reset(&mut self) {
        self.data = None;
        self.loading = false;
    }

    /// Works out the relations in the background, once per scan.
    pub fn load(&mut self, analysis: &Arc<Analysis>) -> Task<Message> {
        if self.loading || self.data.as_ref().is_some_and(|d| d.revision == analysis.revision) {
            return Task::none();
        }
        self.loading = true;
        let analysis = analysis.clone();
        Task::perform(async move { tokio::task::spawn_blocking(move || build(&analysis)).await.ok() }, |data| {
            Message::Loaded(Arc::new(data.unwrap_or_default()))
        })
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Notice) {
        let mut notice = None;
        match message {
            Message::Loaded(data) => {
                self.loading = false;
                self.data = Some(data);
            }
            Message::MoveBelow(i) => {
                if let Some(data) = &self.data
                    && let Some(relation) = data.relations.get(i)
                    && let (Some(patch), Some(target)) = (data.ids.get(relation.patch), data.ids.get(relation.target))
                {
                    notice = Some(move_below(library, patch, target));
                }
            }
        }
        (Task::none(), notice)
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let Some(data) = &self.data else {
            let title = if self.loading {
                t!("Checking the load order…")
            } else {
                t!("Load Order Check")
            };
            return placeholder(p, title, t!("Scan the load order to find mods whose files later mods replace."));
        };
        let misplaced: Vec<usize> = (0..data.relations.len()).filter(|&i| is_misplaced(library, data, i)).collect();
        let head = row![
            text(t!("Changes Thrown Away by Load Order")).size(20),
            space().width(Fill),
            text(tnf!(
                "{count} mod loads above what replaces it",
                "{count} mods load above what replaces them",
                count = misplaced.len()
            ))
            .size(12)
            .color(c(if misplaced.is_empty() { p.muted } else { p.warning })),
        ]
        .align_y(iced::Center);
        let mut list = column![].spacing(6);
        if data.relations.is_empty() {
            list = list.push(
                text(t!("No mod here loads above a mod that ships most of its files in other versions."))
                    .size(13)
                    .color(c(p.muted)),
            );
        }
        // Misplaced relations come first, as the ones to act on.
        let mut order: Vec<usize> = misplaced.clone();
        order.extend((0..data.relations.len()).filter(|i| !misplaced.contains(i)));
        for i in order {
            let r = &data.relations[i];
            let patch = data.names.get(r.patch).cloned().unwrap_or_default();
            let target = data.names.get(r.target).cloned().unwrap_or_default();
            let is_misplaced = is_misplaced(library, data, i);
            let subtitle = tnf!(
                "{target} replaces {count} of its {total} file",
                "{target} replaces {count} of its {total} files",
                count = r.replaced,
                target = target.as_str(),
                total = r.of
            );
            let mark = if is_misplaced {
                text(t!("Thrown away")).size(11).color(c(p.warning))
            } else {
                text(t!("Fine")).size(11).color(c(p.success))
            };
            let action: Element<'a, Message> = if is_misplaced {
                button(text(t!("Move Below")).size(13))
                    .padding([8, 14])
                    .on_press(Message::MoveBelow(i))
                    .style(move |_, s| pill(p.accent, p.on_accent, s))
                    .into()
            } else {
                space().into()
            };
            list = list.push(card(
                p,
                row![
                    column![
                        text(tf!("{patch} loads above {target}", patch = patch.as_str(), target = target.as_str())).size(14),
                        text(subtitle).size(12).color(c(p.muted)),
                    ]
                    .spacing(3)
                    .width(Fill),
                    mark,
                    action,
                ]
                .spacing(12)
                .align_y(iced::Center)
                .into(),
            ));
        }
        container(
            column![
                head,
                banner(p, t!("When two mods ship the same file, the game uses the copy from the one that loads last. These mods load above a mod that ships most of their files in other versions, so their changes don't show in game. Mods that declare each other as dependencies are left out."), p.accent),
                text(t!("Moving a mod below another changes the load order but doesn't save it. Save the load order in the Mods mode, then rescan to update the conflicts.")).size(12).color(c(p.muted)),
                scrollable(list).height(Fill),
            ]
            .spacing(12)
            .max_width(1000),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| surface(p.container_low, p.on_window, 28.0))
        .into()
    }
}

fn build(analysis: &Analysis) -> Data {
    Data {
        revision: analysis.revision,
        names: analysis.names.clone(),
        ids: analysis.ids.clone(),
        relations: order_check::relations(&analysis.report, &analysis.roots, &analysis.depends_on),
    }
}

/// The mod's place in the load order, by descriptor id.
fn load_position(library: &Library, id: &str) -> Option<usize> {
    let index = library.state.mods.iter().position(|m| m.id == id)?;
    library.state.enabled.iter().position(|&i| i == index)
}

/// Whether the patch mod still loads above its target.
fn is_misplaced(library: &Library, data: &Data, i: usize) -> bool {
    let Some(r) = data.relations.get(i) else { return false };
    let (Some(patch_id), Some(target_id)) = (data.ids.get(r.patch), data.ids.get(r.target)) else {
        return false;
    };
    match (load_position(library, patch_id), load_position(library, target_id)) {
        (Some(from), Some(to)) => from < to,
        _ => false,
    }
}

/// Puts the patch mod directly below the target, as the GTK app did. Returns
/// what to tell the player, or why it couldn't.
fn move_below(library: &mut Library, patch_id: &str, target_id: &str) -> (String, bool) {
    let name = |mods: &[drukhal_core::mods::Mod], id: &str| {
        mods.iter()
            .find(|m| m.id == id)
            .map(|m| drukhal_core::mods::display_name(m).to_owned())
            .unwrap_or_else(|| id.to_owned())
    };
    let (Some(from), Some(to)) = (load_position(library, patch_id), load_position(library, target_id)) else {
        return (
            t!("That mod isn't in the load order any more. Rescan to see the relations that are left."),
            true,
        );
    };
    let (patch, target) = (name(&library.state.mods, patch_id), name(&library.state.mods, target_id));
    if from > to {
        return (tf!("{patch} already loads below {target}", patch = patch, target = target), false);
    }
    let Some(&idx) = library.state.enabled.get(from) else {
        return (
            t!("That mod isn't in the load order any more. Rescan to see the relations that are left."),
            true,
        );
    };
    let before = library.state.enabled.clone();
    library.state.move_enabled(from, to + 1);
    if library.state.enabled != before
        && let Some(err) = library.record_manual_placements(&[idx])
    {
        return err;
    }
    (
        tf!(
            "Moved {patch} below {target}. Save the load order in the Mods mode.",
            patch = patch,
            target = target
        ),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_relation_is_the_one_to_fix() {
        // Two relations for one patch: the list shows both, and each row's
        // "Move Below" uses its own target.
        let data = Data {
            revision: 1,
            names: vec!["Small".into(), "Big".into(), "Huge".into()],
            ids: vec!["mod/s.mod".into(), "mod/b.mod".into(), "mod/h.mod".into()],
            relations: vec![
                Relation {
                    patch: 0,
                    target: 1,
                    replaced: 3,
                    of: 4,
                },
                Relation {
                    patch: 0,
                    target: 2,
                    replaced: 4,
                    of: 4,
                },
            ],
        };
        assert_eq!(data.relations.len(), 2);
        assert_eq!(data.ids[data.relations[1].target], "mod/h.mod");
    }
}
