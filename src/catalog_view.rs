//! Resolved Game Encyclopedia (Catalog) view with curated categories, generic
//! `common/*` folder browsing, Entity Inspector, Send to Patch, and entry point
//! to the interactive Tech Tree Whiteboard.
//!
//! Adapted from Codex: Stellaris `catalog/`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::sync::Arc;

use drukhal_core::catalog::{self, CatalogEntry, CatalogIndex};
use drukhal_core::merge::validate;
use iced::widget::{button, column, container, row, scrollable, space, text, text_input};
use iced::{Element, Fill, Task};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, c, chip, filter_chip, ghost, icon, icons, pill, search_field, surface};
use crate::tech_whiteboard_view;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProvenanceFilter {
    All,
    Overridden,
    Modded,
    Vanilla,
}

#[derive(Debug, Clone)]
pub enum Message {
    Build,
    Built(u64, Arc<CatalogIndex>),
    SelectCategory(String),
    Search(String),
    Filter(ProvenanceFilter),
    SelectEntry(String, String),
    SendToPatch,
    OpenWhiteboard,
    Whiteboard(tech_whiteboard_view::Message),
}

pub struct State {
    index: Option<Arc<CatalogIndex>>,
    loading: bool,
    run: u64,
    category: String,
    search: String,
    filter: ProvenanceFilter,
    selected: Option<(String, String)>,
    whiteboard_open: bool,
    whiteboard: tech_whiteboard_view::State,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            index: None,
            loading: false,
            run: 0,
            category: "technology".to_owned(),
            search: String::new(),
            filter: ProvenanceFilter::All,
            selected: None,
            whiteboard_open: false,
            whiteboard: tech_whiteboard_view::State::new(),
        }
    }

    pub fn open_whiteboard(&mut self, library: &Library) -> Task<Message> {
        self.whiteboard_open = true;
        if self.index.is_none() && !self.loading {
            self.start_build(library)
        } else {
            Task::none()
        }
    }

    pub fn start_build(&mut self, library: &Library) -> Task<Message> {
        if self.loading {
            return Task::none();
        }
        self.loading = true;
        self.run = self.run.wrapping_add(1);
        let run = self.run;
        let mods = library.state.mods.clone();
        let enabled = library.state.enabled.clone();
        let game_dir = library.game.as_ref().map(|g| g.dir.clone());
        let lang = library
            .settings
            .game
            .languages(&library.user_dir)
            .into_iter()
            .next()
            .unwrap_or_else(|| "english".to_owned());
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || catalog::build_catalog(&mods, &enabled, game_dir.as_deref(), &lang))
                    .await
                    .unwrap_or_default()
            },
            move |idx| Message::Built(run, Arc::new(idx)),
        )
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Option<(String, bool)>) {
        match message {
            Message::Build => (self.start_build(library), None),
            Message::Built(run, idx) => {
                if run == self.run {
                    self.loading = false;
                    if !idx.categories.iter().any(|(id, _, _)| id == &self.category)
                        && let Some((first, _, _)) = idx.categories.first()
                    {
                        self.category = first.clone();
                    }
                    self.index = Some(idx);
                }
                (Task::none(), None)
            }
            Message::SelectCategory(cat) => {
                self.category = cat;
                self.selected = None;
                (Task::none(), None)
            }
            Message::Search(q) => {
                self.search = q;
                (Task::none(), None)
            }
            Message::Filter(f) => {
                self.filter = f;
                (Task::none(), None)
            }
            Message::SelectEntry(folder, id) => {
                self.selected = Some((folder, id));
                (Task::none(), None)
            }
            Message::SendToPatch => {
                let (Some(idx), Some((folder, id))) = (&self.index, &self.selected) else {
                    return (Task::none(), None);
                };
                let Some(entry) = idx.entries.iter().find(|e| &e.folder == folder && &e.id == id) else {
                    return (Task::none(), None);
                };
                let checked = validate::validate_object_since(&entry.folder, &entry.id, &entry.raw_script, None, &[], &[], None);
                if !checked.is_ok() {
                    let err = checked.error_summary().unwrap_or_else(|| t!("validation failed"));
                    return (Task::none(), Some((tf!("Could not send to patch: {error}", error = err), true)));
                }
                match library.save_merge(&entry.folder, &entry.id, &checked.normalized, Vec::new()) {
                    Ok(_) => {
                        library.state.pin_patch();
                        (Task::none(), Some((tf!("Saved “{id}” to the merged patch.", id = entry.id.as_str()), false)))
                    }
                    Err(e) => (Task::none(), Some((e, true))),
                }
            }
            Message::OpenWhiteboard => (self.open_whiteboard(library), None),
            Message::Whiteboard(m) => {
                let Some(idx) = self.index.clone() else {
                    if matches!(m, tech_whiteboard_view::Message::Back) {
                        self.whiteboard_open = false;
                    }
                    return (Task::none(), None);
                };
                let (close, notice) = self.whiteboard.update(library, &idx, m);
                if close {
                    self.whiteboard_open = false;
                }
                (Task::none(), notice)
            }
        }
    }

    pub fn view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        if self.whiteboard_open
            && let Some(idx) = &self.index
        {
            return self.whiteboard.view(idx, p).map(Message::Whiteboard);
        }

        let build_btn = button(
            row![
                icon(icons::REFRESH, 14, p.on_accent),
                text(if self.loading {
                    t!("Building…")
                } else if self.index.is_some() {
                    t!("Refresh Catalog")
                } else {
                    t!("Build Catalog")
                })
                .size(13)
                .color(c(p.on_accent)),
            ]
            .spacing(6)
            .align_y(iced::Center),
        )
        .padding([7, 14])
        .on_press_maybe((!self.loading).then_some(Message::Build))
        .style(move |_, s| pill(p.accent, p.on_accent, s));

        let wb_btn = button(text(t!("Tech Whiteboard…")).size(13))
            .padding([7, 14])
            .on_press(Message::OpenWhiteboard)
            .style(move |_, s| pill(p.container_high, p.on_window, s));

        let head = row![text(t!("Game Encyclopedia")).size(20), space().width(Fill), wb_btn, build_btn,]
            .spacing(8)
            .align_y(iced::Center);

        let Some(idx) = &self.index else {
            let msg = if self.loading {
                t!("Resolving localisation, objects, and technology graph across vanilla and enabled mods…")
            } else {
                t!("Build the resolved Encyclopedia to inspect winning game entities, localisation, provenance, and edit the Tech Tree Whiteboard.")
            };
            return column![head, container(text(msg).size(13).color(c(p.muted))).center(Fill)]
                .spacing(12)
                .height(Fill)
                .into();
        };

        // Left category rail
        let mut rail = column![].spacing(4);
        for (cat_id, cat_name, count) in &idx.categories {
            let active = &self.category == cat_id;
            rail = rail.push(
                button(
                    row![
                        text(cat_name.clone()).size(12).width(Fill),
                        text(count.to_string()).size(11).font(MONO).color(c(p.muted)),
                    ]
                    .spacing(6)
                    .align_y(iced::Center),
                )
                .width(Fill)
                .padding([6, 10])
                .on_press(Message::SelectCategory(cat_id.clone()))
                .style(move |_, s| filter_chip(p, active, s)),
            );
        }
        let rail_pane = container(scrollable(rail).height(Fill))
            .width(210)
            .padding(8)
            .style(move |_| surface(p.container_low, p.on_window, 12.0));

        // Center searchable list
        let search = text_input(&t!("Search entries…"), &self.search)
            .on_input(Message::Search)
            .padding([6, 12])
            .width(Fill)
            .style(move |_, s| search_field(p, s));

        let mut filters = row![].spacing(4);
        for (f, label) in [
            (ProvenanceFilter::All, t!("All")),
            (ProvenanceFilter::Overridden, t!("Overridden")),
            (ProvenanceFilter::Modded, t!("Modded")),
            (ProvenanceFilter::Vanilla, t!("Vanilla")),
        ] {
            let active = self.filter == f;
            filters = filters.push(
                button(text(label).size(11))
                    .padding([4, 8])
                    .on_press(Message::Filter(f))
                    .style(move |_, s| filter_chip(p, active, s)),
            );
        }

        let q = self.search.trim().to_ascii_lowercase();
        let all_matching: Vec<&CatalogEntry> = idx
            .entries_in(&self.category)
            .filter(|e| match self.filter {
                ProvenanceFilter::All => true,
                ProvenanceFilter::Overridden => !e.overridden_by.is_empty(),
                ProvenanceFilter::Modded => !e.is_vanilla,
                ProvenanceFilter::Vanilla => e.is_vanilla,
            })
            .filter(|e| q.is_empty() || e.id.to_ascii_lowercase().contains(&q) || e.display_name.to_ascii_lowercase().contains(&q))
            .collect();
        let total_matches = all_matching.len();
        let matching = all_matching.into_iter().take(200);

        let mut list = column![].spacing(4);
        for e in matching {
            let is_sel = self.selected.as_ref().is_some_and(|(f, id)| f == &e.folder && id == &e.id);
            let mut badges = row![].spacing(4);
            badges = badges.push(chip(e.winner_mod.clone(), if e.is_vanilla { p.muted } else { p.accent }));
            if !e.overridden_by.is_empty() {
                badges = badges.push(chip(tf!("{count} overridden", count = e.overridden_by.len()), p.warning));
            }
            list = list.push(
                button(
                    column![
                        text(e.display_name.clone()).size(13).color(c(p.on_window)),
                        text(e.id.clone()).size(10).font(MONO).color(c(p.muted)),
                        badges,
                    ]
                    .spacing(2),
                )
                .width(Fill)
                .padding([7, 10])
                .on_press(Message::SelectEntry(e.folder.clone(), e.id.clone()))
                .style(move |_, s| if is_sel { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) }),
            );
        }
        if total_matches > 200 {
            list = list.push(
                container(
                    text(tf!("Showing 200 of {total} — narrow your search", total = total_matches))
                        .size(11)
                        .color(c(p.muted)),
                )
                .padding([8, 10]),
            );
        }
        let list_pane = container(column![search, filters, scrollable(list).height(Fill)].spacing(8).height(Fill))
            .width(320)
            .padding(8)
            .style(move |_| surface(p.container, p.on_window, 12.0));

        // Right Entity Inspector
        let inspector: Element<'a, Message> = match self
            .selected
            .as_ref()
            .and_then(|(f, id)| idx.entries.iter().find(|e| &e.folder == f && &e.id == id))
        {
            None => container(
                text(t!("Select an entry to inspect its resolved stats, provenance, and script."))
                    .size(13)
                    .color(c(p.muted)),
            )
            .center(Fill)
            .into(),
            Some(e) => {
                let mut col = column![
                    row![
                        column![
                            text(e.display_name.clone()).size(18),
                            text(format!("{} / {}", e.folder, e.id)).size(11).font(MONO).color(c(p.muted)),
                        ]
                        .spacing(2)
                        .width(Fill),
                        button(text(t!("Send to Patch")).size(12).color(c(p.on_accent)))
                            .padding([6, 12])
                            .on_press(Message::SendToPatch)
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                ]
                .spacing(8);

                if !e.description.is_empty() {
                    col = col.push(text(e.description.clone()).size(13).color(c(p.on_window)));
                }

                let mut prov = row![chip(tf!("Winner: {name}", name = e.winner_mod.as_str()), p.accent)].spacing(6);
                if !e.overridden_by.is_empty() {
                    prov = prov.push(chip(tf!("Overrides: {list}", list = e.overridden_by.join(", ")), p.warning));
                }
                col = col.push(prov);
                col = col.push(text(e.winner_file.clone()).size(11).font(MONO).color(c(p.muted)));

                if !e.summary_fields.is_empty() {
                    let mut attrs = column![].spacing(3);
                    for (k, v) in &e.summary_fields {
                        attrs = attrs.push(
                            row![
                                text(k.clone()).size(11).font(MONO).color(c(p.muted)).width(160),
                                text(v.clone()).size(11).font(MONO).color(c(p.on_window)),
                            ]
                            .spacing(6),
                        );
                    }
                    col = col.push(
                        container(attrs)
                            .padding(8)
                            .width(Fill)
                            .style(move |_| surface(p.container_low, p.on_window, 10.0)),
                    );
                }

                col = col.push(
                    container(scrollable(text(e.raw_script.clone()).size(11).font(MONO).color(c(p.on_window))))
                        .padding(10)
                        .width(Fill)
                        .height(Fill)
                        .style(move |_| surface(p.container_low, p.on_window, 10.0)),
                );
                scrollable(col).height(Fill).into()
            }
        };

        let inspector_pane = container(inspector)
            .padding(12)
            .width(Fill)
            .height(Fill)
            .style(move |_| surface(p.container, p.on_window, 12.0));

        column![head, row![rail_pane, list_pane, inspector_pane].spacing(10).height(Fill)]
            .spacing(10)
            .height(Fill)
            .into()
    }
}
