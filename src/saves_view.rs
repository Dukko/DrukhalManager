//! The Saves page: the campaigns played from here, the save the game would
//! continue, and the warning before continuing one with a different load
//! order.

use std::collections::HashSet;

use drukhal_core::mods::saves::{self, Played};
use drukhal_core::paradox::session;
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text};
use iced::{Background, Color, Element, Fill, Shadow, Vector};

use crate::library::Library;
use crate::logs_view::age;
use crate::palette::Palette;
use crate::style::{MONO, c, filled_chip, ghost, icon, icons, pill, surface};

pub struct State {
    saves: saves::Saves,
    last: Option<session::LastSave>,
    /// The `.sav` files the game has, most recently written first.
    files: Vec<session::SaveFile>,
    /// Campaigns whose mods are unfolded, by save folder.
    open: HashSet<String>,
    /// The continue warning, while it's open.
    confirm: Option<Confirm>,
    /// The save being deleted, while that warning is open.
    deleting: Option<session::SaveFile>,
}

struct Confirm {
    last: session::LastSave,
    played: Played,
    difference: saves::Difference,
    resume: bool,
}

/// What the app should do after a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    None,
    Launch { resume: bool, force: bool },
}

#[derive(Debug, Clone)]
pub enum Message {
    Toggle(String),
    Launch {
        resume: bool,
    },
    ConfirmLaunch,
    ConfirmSwitch,
    ConfirmCancel,
    OpenFolder,
    /// Points the game's continue file at this save, then continues it.
    ContinueFile(session::SaveFile),
    /// Removes a save, after the warning is answered.
    DeleteFile(session::SaveFile),
    ConfirmDelete,
    CancelDelete,
}

impl State {
    pub fn new(library: &Library) -> Self {
        let mut state = Self {
            saves: saves::Saves::default(),
            last: None,
            files: Vec::new(),
            open: HashSet::new(),
            confirm: None,
            deleting: None,
        };
        state.refresh(library);
        state
    }

    pub fn refresh(&mut self, library: &Library) {
        self.saves = library.recorded_saves();
        self.last = library.last_save();
        self.files = session::save_files(&library.user_dir);
    }

    /// Closes the warning if Escape should. Returns whether it did.
    pub fn escape(&mut self) -> bool {
        if self.deleting.take().is_some() {
            return true;
        }
        self.confirm.take().is_some()
    }

    /// Opens the continue warning when the save was played with another load
    /// order. Returns whether it opened.
    pub fn open_confirm(&mut self, library: &Library) -> bool {
        let Some((played, last)) = library.campaign_of_last_save() else {
            return false;
        };
        let difference = saves::compare(&played.mods, &library.played().mods);
        if difference.is_empty() {
            return false;
        }
        self.confirm = Some(Confirm {
            last,
            played,
            difference,
            resume: true,
        });
        true
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Effect, Option<(String, bool)>) {
        let mut effect = Effect::None;
        let mut notice = None;
        match message {
            Message::Toggle(folder) => {
                if !self.open.remove(&folder) {
                    self.open.insert(folder);
                }
            }
            Message::Launch { resume } => effect = Effect::Launch { resume, force: false },
            Message::ConfirmLaunch => {
                if let Some(confirm) = self.confirm.take() {
                    effect = Effect::Launch {
                        resume: confirm.resume,
                        force: true,
                    };
                }
            }
            Message::ConfirmSwitch => {
                if let Some(confirm) = self.confirm.take() {
                    match library.switch_collection(&confirm.played.collection) {
                        Ok(message) => {
                            notice = (!message.is_empty()).then_some((message, false));
                            self.refresh(library);
                            effect = Effect::Launch {
                                resume: confirm.resume,
                                force: true,
                            };
                        }
                        Err(e) => notice = Some((e, true)),
                    }
                }
            }
            Message::ConfirmCancel => self.confirm = None,
            Message::OpenFolder => {
                let dir = library.user_dir.join("save games");
                notice = match drukhal_core::platform::open(&dir.to_string_lossy()) {
                    Ok(()) => None,
                    Err(e) => Some((tf!("Could not open the saves folder: {error}", error = e), true)),
                };
            }
            Message::ContinueFile(file) => match session::select_save(&library.user_dir, &file) {
                Ok(()) => {
                    self.refresh(library);
                    effect = Effect::Launch { resume: true, force: false };
                }
                Err(e) => notice = Some((tf!("Could not open that save: {error}", error = e), true)),
            },
            Message::DeleteFile(file) => self.deleting = Some(file),
            Message::ConfirmDelete => {
                if let Some(file) = self.deleting.take() {
                    notice = match std::fs::remove_file(&file.path) {
                        Ok(()) => {
                            self.refresh(library);
                            Some((tf!("Deleted {name}", name = &file.name), false))
                        }
                        Err(e) => Some((tf!("Could not delete {name}: {error}", name = &file.name, error = e), true)),
                    };
                }
            }
            Message::CancelDelete => self.deleting = None,
        }
        (effect, notice)
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let mut layers = stack![self.page(library, p)];
        if let Some(confirm) = &self.confirm {
            layers = layers.push(confirm_overlay(confirm, library, p));
        }
        if let Some(file) = &self.deleting {
            layers = layers.push(delete_overlay(file, p));
        }
        layers.into()
    }

    fn page<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let current = library.played();
        let active = &library.collections.active;
        let head = row![
            text(t!("Saves")).size(20),
            space().width(Fill),
            button(
                row![icon(icons::FOLDER, 16, p.on_window), text(t!("Saves folder")).size(13)]
                    .spacing(6)
                    .align_y(iced::Center)
            )
            .padding([8, 14])
            .on_press(Message::OpenFolder)
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        let last = match self.last.as_ref() {
            Some(save) => {
                let title = if save.date.is_empty() {
                    save.empire.clone()
                } else {
                    tf!("{empire}, {date}", empire = &save.empire, date = &save.date)
                };
                let folder = if save.folder.is_empty() {
                    String::new()
                } else {
                    tf!("In {folder}", folder = &save.folder)
                };
                container(
                    column![
                        text(t!("Continue last save")).size(12).color(c(p.accent)),
                        text(title).size(18),
                        text(folder).size(12).color(c(p.muted)),
                        row![
                            button(text(t!("Continue")).size(14).color(c(p.on_accent)))
                                .padding([9, 18])
                                .on_press(Message::Launch { resume: true })
                                .style(move |_, s| pill(p.accent, p.on_accent, s)),
                            button(text(t!("Launch Stellaris")).size(14))
                                .padding([9, 18])
                                .on_press(Message::Launch { resume: false })
                                .style(move |_, s| pill(p.container_high, p.on_window, s)),
                        ]
                        .spacing(8),
                    ]
                    .spacing(6),
                )
                .padding(16)
                .width(Fill)
                .style(move |_| surface(p.container, p.on_window, 28.0))
            }
            None => container(
                column![
                    text(t!("Continue last save")).size(12).color(c(p.accent)),
                    text(t!("No save to continue yet. Launch the game and save once, and it will be here."))
                        .size(13)
                        .color(c(p.muted))
                ]
                .spacing(6),
            )
            .padding(16)
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 28.0)),
        };
        let file_rows: Vec<Element<'a, Message>> = self
            .files
            .iter()
            .map(|file| {
                let continuing = self
                    .last
                    .as_ref()
                    .is_some_and(|last| last.folder == file.folder && (last.date.is_empty() || file.name.ends_with(&last.date)));
                container(
                    row![
                        column![
                            text(file.name.clone()).size(14),
                            text(tf!("In {folder} · {when}", folder = &file.folder, when = age(file.modified)))
                                .size(11)
                                .color(c(p.muted))
                        ]
                        .width(Fill),
                        if continuing {
                            filled_chip(t!("Last save"), p.success, p.window)
                        } else {
                            space().width(0).into()
                        },
                        button(text(t!("Continue")).size(12).color(c(p.on_accent)))
                            .padding([6, 12])
                            .on_press(Message::ContinueFile(file.clone()))
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                        button(text(t!("Launch")).size(12))
                            .padding([6, 12])
                            .on_press(Message::Launch { resume: false })
                            .style(move |_, s| pill(p.container_high, p.on_window, s)),
                        button(text(t!("Delete")).size(12))
                            .padding([6, 12])
                            .on_press(Message::DeleteFile(file.clone()))
                            .style(move |_, s| ghost(p.error, s)),
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                )
                .padding([14, 20])
                .width(Fill)
                .style(move |_| surface(p.container_high, p.on_window, 28.0))
                .into()
            })
            .collect();
        let files = if file_rows.is_empty() {
            column![text(t!("No save files yet: the game's save folder is empty.")).size(13).color(c(p.muted))]
        } else {
            column(file_rows)
        }
        .spacing(6);
        let campaigns: Vec<Element<'a, Message>> = self
            .saves
            .recent()
            .into_iter()
            .map(|(folder, played)| {
                let open = self.open.contains(folder);
                let difference = saves::compare(&played.mods, &current.mods);
                let mut subtitle = tf!(
                    "{collection} · {mods}",
                    collection = &played.collection,
                    mods = tnf!("{count} mod", "{count} mods", count = played.mods.len())
                );
                if !difference.is_empty() {
                    subtitle.push_str(&if played.collection == *active {
                        t!(" · Changed since")
                    } else {
                        t!(" · Not active")
                    });
                }
                let title = if played.date.is_empty() {
                    played.empire.clone()
                } else {
                    tf!("{empire}, {date}", empire = &played.empire, date = &played.date)
                };
                let arrow = if open { icons::DOWN_ARROW } else { icons::NEXT };
                let row = button(
                    row![
                        button(icon(arrow, 14, p.muted))
                            .padding(4)
                            .on_press(Message::Toggle(folder.clone()))
                            .style(move |_, s| ghost(p.muted, s)),
                        column![text(title).size(15), text(subtitle).size(12).color(c(p.muted))].width(Fill),
                        if difference.is_empty() {
                            filled_chip(t!("As it is now"), p.success, p.on_success)
                        } else {
                            filled_chip(t!("Differs"), p.warning, p.on_warning)
                        },
                    ]
                    .spacing(10)
                    .align_y(iced::Center),
                )
                .width(Fill)
                .padding([14, 20])
                .on_press(Message::Toggle(folder.clone()))
                .style(move |_, s| pill(p.container, p.on_window, s));
                let mut body = column![row].spacing(4);
                if open {
                    for id in &played.mods {
                        let name = played.names.get(id).map_or(id.as_str(), String::as_str);
                        body = body.push(
                            container(text(name).size(12))
                                .padding([4, 12])
                                .width(Fill)
                                .style(move |_| surface(p.container_high, p.on_window, 999.0)),
                        );
                    }
                }
                body.into()
            })
            .collect();
        let mut list = column![].spacing(6);
        if campaigns.is_empty() {
            list = list.push(
                text(t!("No saves yet: campaigns played from DrukhalManager are listed here."))
                    .size(13)
                    .color(c(p.muted)),
            );
        }
        for campaign in campaigns {
            list = list.push(campaign);
        }
        container(
            column![
                head,
                last,
                text(t!("Save files")).size(15),
                files,
                text(t!(
                    "The mods each campaign was last played with from DrukhalManager. Continuing one with a different load order asks first."
                ))
                .size(12)
                .color(c(p.muted)),
                scrollable(list).height(Fill),
            ]
            .spacing(12),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| surface(p.container_low, p.on_window, 28.0))
        .into()
    }
}

fn confirm_overlay<'a>(confirm: &'a Confirm, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
    let active = &library.collections.active;
    let mut text_body = if confirm.played.collection == *active {
        tf!(
            "{empire} was last played with “{collection}”, which has changed since:",
            empire = &confirm.last.empire,
            collection = &confirm.played.collection
        )
    } else {
        tf!(
            "{empire} was last played with “{collection}”. “{active}” is active:",
            empire = &confirm.last.empire,
            collection = &confirm.played.collection,
            active = active.as_str()
        )
    };
    let current = library.played();
    let name = |id: &String| {
        confirm
            .played
            .names
            .get(id)
            .or_else(|| current.names.get(id))
            .cloned()
            .unwrap_or_else(|| id.clone())
    };
    let list = |ids: &[String]| {
        let mut names: Vec<String> = ids.iter().take(5).map(name).collect();
        if ids.len() > 5 {
            names.push(tnf!("{count} more", "{count} more", count = ids.len() - 5));
        }
        names.join(", ")
    };
    if !confirm.difference.added.is_empty() {
        text_body.push_str(&tnf!(
            "\n• {count} mod added: {names}",
            "\n• {count} mods added: {names}",
            count = confirm.difference.added.len(),
            names = list(&confirm.difference.added)
        ));
    }
    if !confirm.difference.removed.is_empty() {
        text_body.push_str(&tnf!(
            "\n• {count} mod missing: {names}",
            "\n• {count} mods missing: {names}",
            count = confirm.difference.removed.len(),
            names = list(&confirm.difference.removed)
        ));
    }
    if confirm.difference.reordered {
        text_body.push_str(&t!("\n• The load order is different"));
    }
    text_body.push_str(&t!("\n\nLoading a save with other mods can break it."));
    let can_switch = confirm.played.collection != *active && library.collections.get(&confirm.played.collection).is_some();
    let mut buttons = row![space().width(Fill)].spacing(8);
    buttons = buttons.push(
        button(text(t!("Cancel")).size(14))
            .padding([10, 18])
            .on_press(Message::ConfirmCancel)
            .style(move |_, s| ghost(p.on_window, s)),
    );
    if can_switch {
        buttons = buttons.push(
            button(
                text(tf!("Switch to “{collection}”", collection = &confirm.played.collection))
                    .size(14)
                    .color(c(p.on_accent)),
            )
            .padding([10, 18])
            .on_press(Message::ConfirmSwitch)
            .style(move |_, s| pill(p.accent, p.on_accent, s)),
        );
    }
    buttons = buttons.push(
        button(text(t!("Launch anyway")).size(14))
            .padding([10, 18])
            .on_press(Message::ConfirmLaunch)
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
    );
    let card = container(column![text(t!("Different mods than last time")).size(20), text(text_body).size(13).font(MONO), buttons,].spacing(14))
        .padding(22)
        .width(680)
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
    .on_press(Message::ConfirmCancel);
    stack![scrim, container(opaque(card)).center(Fill)].into()
}

/// The warning before a save is deleted. There's no undo for a file.
fn delete_overlay<'a>(file: &'a session::SaveFile, p: &'a Palette) -> Element<'a, Message> {
    let body = tf!(
        "Delete “{name}” from {folder}? The save file will be gone.",
        name = &file.name,
        folder = &file.folder
    );
    let card = container(
        column![
            text(t!("Delete this save?")).size(20),
            text(body).size(13),
            row![
                space().width(Fill),
                button(text(t!("Cancel")).size(14))
                    .padding([10, 18])
                    .on_press(Message::CancelDelete)
                    .style(move |_, s| ghost(p.on_window, s)),
                button(text(t!("Delete")).size(14).color(c(p.on_accent)))
                    .padding([10, 18])
                    .on_press(Message::ConfirmDelete)
                    .style(move |_, s| pill(p.error, p.on_error, s)),
            ]
            .spacing(8),
        ]
        .spacing(14),
    )
    .padding(22)
    .width(560)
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
    .on_press(Message::CancelDelete);
    stack![scrim, container(opaque(card)).center(Fill)].into()
}
