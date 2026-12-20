//! The details pane beside the load order: a mod's thumbnail, versions,
//! problems with their fixes, what it needs, the name and note the user
//! gave it, and the quick actions.

use std::time::SystemTime;

use drukhal_core::merge::patch;
use drukhal_core::mods::checks::{Issue, Severity};
use drukhal_core::mods::{self, Mod, Source};
use iced::widget::{button, column, container, row, rule, scrollable, space, text, text_editor, text_input};
use iced::{Element, Fill, Length};

use crate::library::Library;
use crate::palette::{Palette, Rgb};
use crate::style::{RADIUS_MD, c, editor_field, ghost, icon, icons, input_field, panel, pill, surface};
use crate::thumbnails;

/// Widget ids so a row menu can focus the name or note field.
pub const ALIAS_INPUT: &str = "mod-alias";
pub const NOTE_INPUT: &str = "mod-note";

#[derive(Debug, Clone)]
pub enum Message {
    Alias(String),
    SaveAlias,
    ClearAlias,
    Note(text_editor::Action),
    SaveNote,
    RemoveNote,
    Up,
    Down,
    Folder,
    Workshop,
    /// Ask to delete a local mod.
    Delete,
    /// A problem's fix: order the mods after what they depend on.
    SortDependencies,
    /// A problem's fix: enable or open what the mod requires.
    GetRequired,
    /// Stop treating a Workshop item as required.
    NotNeeded(u64),
    UndoNotNeeded(u64),
    /// Mark or unmark this outdated mod as fine for the installed game version.
    MarkFine(bool),
    /// A problem's fix: the merges that went out of date are on the Conflicts page.
    ReviewMerges,
    /// The game's errors from last time are on the Logs page.
    ShowLogs,
}

/// What the pane shows that the library alone doesn't say.
pub struct Extras<'a> {
    /// How many conflicts the last scan found for the mod; `None` when
    /// there's no scan of this load order.
    pub conflicts: Option<usize>,
    /// Whether the mod leaves achievements on.
    pub keeps_achievements: bool,
    /// How many errors the game's last log credits to the mod.
    pub game_errors: usize,
    /// A requirement the player just dismissed, and its name, to undo.
    pub dismissed: Option<(u64, &'a str)>,
}

/// Whether something a mod needs is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Need {
    Missing,
    Enabled,
    Disabled,
}

/// The mod's own name, without the player's alias.
fn real_name(library: &Library, i: usize) -> &str {
    mods::display_name(library.mod_at(i))
}

/// What `m` needs, from its descriptor's dependencies and the Workshop
/// requirements, and whether each is installed and on.
fn needs(mods: &[Mod], enabled: &[usize], m: &Mod) -> Vec<(String, Need)> {
    let state = |found: Option<usize>| match found {
        None => Need::Missing,
        Some(i) if enabled.contains(&i) => Need::Enabled,
        Some(_) => Need::Disabled,
    };
    let mut list: Vec<(String, Need)> = m
        .descriptor
        .dependencies
        .iter()
        .map(|dep| {
            (
                dep.trim().to_owned(),
                state(mods.iter().position(|x| x.descriptor.name.trim().eq_ignore_ascii_case(dep.trim()))),
            )
        })
        .collect();
    for r in &m.requires {
        if !list.iter().any(|(name, _)| name.eq_ignore_ascii_case(&r.name)) {
            list.push((r.name.clone(), state(mods.iter().position(|x| x.descriptor.remote_file_id == Some(r.steam_id)))));
        }
    }
    list
}

/// How long ago, in the units a person would say.
fn ago(then: SystemTime) -> String {
    let days = SystemTime::now().duration_since(then).map_or(0, |d| d.as_secs() / 86_400);
    match days {
        0 => t!("today"),
        1 => t!("yesterday"),
        2..=13 => tnf!("{count} day ago", "{count} days ago", count = days),
        14..=59 => tnf!("{count} week ago", "{count} weeks ago", count = days / 7),
        60..=729 => tnf!("{count} month ago", "{count} months ago", count = days / 30),
        _ => tnf!("{count} year ago", "{count} years ago", count = days / 365),
    }
}

/// A problem, and what fixes it where something does.
struct Problem<'a> {
    severity: Severity,
    message: String,
    /// Whether it's about a missing or disabled requirement.
    requirement: bool,
    fix: Option<Element<'a, Message>>,
}

pub fn inspector<'a>(
    library: &'a Library,
    thumbnails: &mut thumbnails::Cache,
    p: &'a Palette,
    selected: Option<usize>,
    alias: &'a str,
    note: &'a text_editor::Content,
    extras: &Extras<'a>,
) -> Element<'a, Message> {
    let Some(i) = selected.filter(|&i| i < library.state.mods.len()) else {
        return container(text(t!("Pick a mod to see it here.")).size(14).color(c(p.muted)))
            .padding(20)
            .width(Length::FillPortion(2))
            .height(Fill)
            .style(move |_| panel(p))
            .into();
    };
    let m = library.mod_at(i);
    let pos = library.state.enabled.iter().position(|&e| e == i);
    let fact = |value: String, label: String| column![text(value).size(18), text(label).size(12).color(c(p.muted))].spacing(2).width(Fill);
    let small = |label: String, message: Message, primary: bool| {
        button(text(label).size(12))
            .padding([5, 12])
            .on_press(message)
            .style(move |_, s| if primary { pill(p.secondary, p.on_window, s) } else { ghost(p.muted, s) })
    };

    let mut found: Vec<Problem<'a>> = Vec::new();
    if let Some(error) = &m.error {
        found.push(Problem {
            severity: Severity::Warning,
            message: error.clone(),
            requirement: false,
            fix: None,
        });
    }
    if patch::is_patch(&m.id) {
        let untracked = library.stale.iter().filter(|s| s.untracked).count();
        let outdated = library.stale.len() - untracked;
        let review = || Some(small(t!("Review"), Message::ReviewMerges, true).into());
        if untracked > 0 {
            found.push(Problem {
                severity: Severity::Warning,
                message: tnf!(
                    "{count} merge saved by an older version needs checking; see the Conflicts page",
                    "{count} merges saved by an older version need checking; see the Conflicts page",
                    count = untracked
                ),
                requirement: false,
                fix: review(),
            });
        }
        if outdated > 0 {
            found.push(Problem {
                severity: Severity::Warning,
                message: tnf!(
                    "{count} merge or fix is out of date because mods changed; see the Conflicts page",
                    "{count} merges or fixes are out of date because mods changed; see the Conflicts page",
                    count = outdated
                ),
                requirement: false,
                fix: review(),
            });
        }
    }
    for issue in library.issues.get(&i).map(Vec::as_slice).unwrap_or_default() {
        found.push(problem_of(issue, m, &small));
    }
    found.sort_by_key(|problem| std::cmp::Reverse(problem.severity));
    let mut problems = column![].spacing(6);
    if let Some((id, name)) = extras.dismissed {
        let notice = tf!("“{name}” is no longer treated as required", name = name);
        problems = problems.push(
            container(
                row![
                    icon(icons::INFO, 18, p.muted),
                    text(notice).size(13).width(Fill),
                    small(t!("Undo"), Message::UndoNotNeeded(id), true)
                ]
                .spacing(12)
                .align_y(iced::Center),
            )
            .padding([14, 20])
            .width(Fill)
            .style(move |_| surface(p.container_high, p.on_window, 28.0)),
        );
    }
    let ws_confirmed = drukhal_core::mods::collections::steam_id_of(&m.id)
        .or(m.descriptor.remote_file_id)
        .and_then(|id| library.workshop_signals.get(&id))
        .and_then(|sig| sig.confirmed_for_game.as_deref());
    let supported = m.descriptor.game_version();
    let marked_fine_version = library.game_version().and_then(|game| {
        let mismatched = !supported.is_empty() && !drukhal_core::mods::checks::version_matches(supported, game);
        (mismatched && library.settings.is_fine_for(&m.id, game)).then(|| format!("v{}", drukhal_core::mods::game_update::major_minor(game)))
    });
    let has_attention = !found.is_empty() || extras.dismissed.is_some() || ws_confirmed.is_some() || marked_fine_version.is_some();
    for problem in found {
        problems = problems.push(issue_card(problem, p));
    }
    if let Some(version) = marked_fine_version {
        problems = problems.push(
            container(
                row![
                    icon(icons::OK, 16, p.success),
                    text(tf!("Marked as fine for Stellaris {version}.", version = version))
                        .size(12)
                        .color(c(p.success))
                        .width(Fill),
                    small(t!("Unmark"), Message::MarkFine(false), false),
                ]
                .spacing(8)
                .align_y(iced::Center),
            )
            .padding([10, 14])
            .width(Fill)
            .style(move |_| surface(p.container_high, p.on_window, RADIUS_MD)),
        );
    }
    if let Some(token) = ws_confirmed {
        problems = problems.push(
            container(
                row![
                    icon(icons::OK, 16, p.success),
                    text(tf!("Workshop page mentions compatibility with {token}.", token = token))
                        .size(12)
                        .color(c(p.success)),
                ]
                .spacing(8)
                .align_y(iced::Center),
            )
            .padding([10, 14])
            .width(Fill)
            .style(move |_| surface(p.container_high, p.on_window, 14.0)),
        );
    }

    let overrides = match extras.conflicts {
        _ if pos.is_none() => "—".to_owned(),
        Some(0) => t!("None"),
        Some(n) => tnf!("{count} conflict", "{count} conflicts", count = n),
        None => t!("Not scanned"),
    };
    let stat = |title: String, value: String, tone: Rgb| {
        container(column![text(title).size(11).color(c(p.muted)), text(value).size(14).color(c(tone))].spacing(2))
            .padding([8, 12])
            .width(Fill)
            .style(move |_| surface(p.container_high, p.on_window, 20.0))
    };
    let errors: Element<'a, Message> = if extras.game_errors > 0 {
        let label = tnf!("{count} error", "{count} errors", count = extras.game_errors);
        button(column![text(t!("Last game")).size(11).color(c(p.muted)), text(label).size(14).color(c(p.warning))].spacing(2))
            .padding([8, 12])
            .width(Fill)
            .on_press(Message::ShowLogs)
            .style(move |_, s| {
                let mut st = pill(p.container_high, p.on_window, s);
                st.border.radius = 20.0.into();
                st
            })
            .into()
    } else {
        stat(t!("Last game"), t!("No errors"), p.on_window).into()
    };
    let stats = row![
        stat(t!("Conflicts"), overrides, p.on_window),
        stat(
            t!("Achievements"),
            if extras.keeps_achievements { t!("Kept") } else { t!("Turns them off") },
            if extras.keeps_achievements { p.on_window } else { p.warning }
        ),
        errors,
    ]
    .spacing(8);

    let tags = m.descriptor.tags.join(" · ");
    let subtitle = if tags.is_empty() { m.id.clone() } else { tags };
    let mut when = Vec::new();
    if !m.descriptor.game_version().is_empty() {
        when.push(tf!("Supports {version}", version = m.descriptor.game_version()));
    }
    if let Some(updated) = m.updated() {
        when.push(tf!("updated {when}", when = ago(updated)));
    }
    let quiet = |label: String, glyph: &'static [u8], msg: Option<Message>| {
        button(row![icon(glyph, 16, p.on_window), text(label).size(13)].spacing(6).align_y(iced::Center))
            .padding([8, 14])
            .on_press_maybe(msg)
            .style(move |_, s| pill(p.container_high, p.on_window, s))
    };
    let alias_hint = if m.descriptor.name.trim().is_empty() {
        t!("Name, as the mod doesn't give one")
    } else {
        tf!("Name shown instead of “{name}”", name = real_name(library, i))
    };
    let saved_alias = library.settings.aliases.get(&m.id).map_or("", String::as_str);
    let alias_saved = !saved_alias.is_empty();
    let alias_dirty = alias.trim() != saved_alias;
    let saved_note = library.settings.notes.get(&m.id).map_or("", String::as_str);
    let note_dirty = note.text().trim() != saved_note;
    let mut actions = row![
        quiet(t!("Up"), icons::UP, pos.filter(|&p| p > 0).map(|_| Message::Up)),
        quiet(
            t!("Down"),
            icons::DOWN_ARROW,
            pos.filter(|&p| p + 1 < library.state.enabled.len()).map(|_| Message::Down)
        ),
        quiet(t!("Folder"), icons::FOLDER, m.content.is_some().then_some(Message::Folder)),
        quiet(t!("Workshop"), icons::LINK, m.descriptor.remote_file_id.map(|_| Message::Workshop)),
    ];
    if mods::remove::can_delete(m) {
        actions = actions.push(
            button(
                row![icon(icons::TRASH, 16, p.error), text(t!("Delete…")).size(13).color(c(p.error))]
                    .spacing(6)
                    .align_y(iced::Center),
            )
            .padding([8, 14])
            .on_press(Message::Delete)
            .style(move |_, s| ghost(p.error, s)),
        );
    }
    let actions = actions.spacing(6).align_y(iced::Center).wrap().vertical_spacing(6);

    let needed = needs(&library.state.mods, &library.state.enabled, m);
    let needs_list: Element<'a, Message> = if needed.is_empty() {
        space().height(0).into()
    } else {
        let mut list = column![text(t!("Needs")).size(14)].spacing(4);
        for (name, state) in needed {
            let (label, tone) = match state {
                Need::Missing => (t!("not installed"), p.warning),
                Need::Enabled => (t!("enabled"), p.muted),
                Need::Disabled => (t!("disabled"), p.warning),
            };
            list = list.push(
                container(
                    row![text(name).size(13).width(Fill), text(label).size(12).color(c(tone))]
                        .spacing(8)
                        .align_y(iced::Center),
                )
                .padding([6, 12])
                .width(Fill)
                .style(move |_| surface(p.container_high, p.on_window, 16.0)),
            );
        }
        list.into()
    };

    let mut body_items = column![].spacing(10);
    if has_attention {
        body_items = body_items.push(text(t!("Needs attention")).size(14)).push(problems);
    }
    let updated_label = m.updated().map_or_else(|| "–".to_owned(), ago);
    body_items = body_items
        .push(stats)
        .push(
            row![
                fact(
                    if m.descriptor.version.is_empty() {
                        "–".to_owned()
                    } else {
                        m.descriptor.version.clone()
                    },
                    t!("mod version")
                ),
                fact(pos.map_or_else(|| "–".to_owned(), |pos| format!("#{}", pos + 1)), t!("in load order")),
                fact(updated_label, t!("updated")),
            ]
            .spacing(12),
        )
        .push(needs_list)
        .push(
            row![
                text(t!("Your name for it")).size(12).color(c(p.muted)),
                space().width(Fill),
                (!alias_dirty && alias_saved).then(|| text(t!("Saved")).size(11).color(c(p.success))),
            ]
            .align_y(iced::Center),
        )
        .push(
            row![
                text_input(&alias_hint, alias)
                    .id(ALIAS_INPUT)
                    .on_input(Message::Alias)
                    .on_submit(Message::SaveAlias)
                    .padding([8, 12])
                    .width(Fill)
                    .style(move |_, s| input_field(p, s)),
                button(text(t!("Save")).size(12).color(c(if alias_dirty { p.on_accent } else { p.muted })))
                    .padding([8, 12])
                    .on_press_maybe(alias_dirty.then_some(Message::SaveAlias))
                    .style(move |_, s| {
                        if alias_dirty {
                            pill(p.accent, p.on_accent, s)
                        } else {
                            pill(p.container_high, p.muted, s)
                        }
                    }),
                button(text(if alias_saved { t!("Reset") } else { t!("Mod's name") }).size(12))
                    .padding([8, 12])
                    .on_press_maybe((alias_saved || !alias.is_empty()).then_some(Message::ClearAlias))
                    .style(move |_, s| ghost(p.muted, s)),
            ]
            .spacing(6)
            .align_y(iced::Center),
        )
        .push(
            row![
                text(t!("Notes on this mod")).size(12).color(c(p.muted)),
                space().width(Fill),
                (!note_dirty && !saved_note.is_empty()).then(|| text(t!("Saved")).size(11).color(c(p.success))),
            ]
            .align_y(iced::Center),
        )
        .push(
            text_editor(note)
                .id(NOTE_INPUT)
                .on_action(Message::Note)
                .padding(10)
                .height(92)
                .style(move |_, s| editor_field(p, s)),
        )
        .push(
            row![
                button(text(t!("Save note")).size(12).color(c(if note_dirty { p.on_accent } else { p.muted })))
                    .padding([6, 12])
                    .on_press_maybe(note_dirty.then_some(Message::SaveNote))
                    .style(move |_, s| {
                        if note_dirty {
                            pill(p.accent, p.on_accent, s)
                        } else {
                            pill(p.container_high, p.muted, s)
                        }
                    }),
                button(text(t!("Remove note")).size(12))
                    .padding([6, 12])
                    .on_press_maybe((!saved_note.is_empty() || !note.text().trim().is_empty()).then_some(Message::RemoveNote))
                    .style(move |_, s| ghost(p.muted, s)),
            ]
            .spacing(6),
        );

    container(
        column![
            row![
                thumbnails.rounded(m, 64, p, 8.0),
                column![
                    text(if m.source == Source::Workshop { t!("WORKSHOP") } else { t!("LOCAL") })
                        .size(11)
                        .color(c(p.accent)),
                    text(library.settings.aliases.get(&m.id).map_or_else(|| real_name(library, i), String::as_str)).size(18),
                    text(subtitle).size(12).color(c(p.muted)),
                    text(when.join(" · ")).size(12).color(c(p.muted)),
                ]
                .spacing(2)
                .width(Fill),
            ]
            .spacing(12)
            .align_y(iced::Center),
            actions,
            rule::horizontal(1).style(move |_| rule::Style {
                color: c(p.outline.mix(p.window, 0.5)),
                radius: 0.0.into(),
                fill_mode: rule::FillMode::Full,
                snap: true
            }),
            scrollable(body_items.padding([2, 4])).height(Fill),
        ]
        .spacing(10),
    )
    .width(Length::FillPortion(2))
    .height(Fill)
    .padding(16)
    .style(move |_| panel(p))
    .into()
}

/// An issue with its fix: Sort where sorting cures it, Get and Not Needed
/// for a requirement.
fn problem_of<'a>(issue: &Issue, m: &Mod, small: &impl Fn(String, Message, bool) -> button::Button<'a, Message>) -> Problem<'a> {
    let fix: Option<Element<'a, Message>> = if issue.fixed_by_sorting {
        Some(small(t!("Sort"), Message::SortDependencies, true).into())
    } else if issue.outdated {
        Some(small(t!("Mark as Fine"), Message::MarkFine(true), true).into())
    } else if let Some((steam_id, _)) = issue.requirement {
        let mut actions = column![small(t!("Get"), Message::GetRequired, true)].spacing(4);
        if let Some(required) = m.requires.iter().find(|r| r.steam_id == steam_id) {
            actions = actions.push(tooltip_not_needed(small(t!("Not Needed"), Message::NotNeeded(steam_id), false), &required.name));
        }
        Some(actions.into())
    } else {
        None
    };
    Problem {
        severity: issue.severity,
        message: issue.message.clone(),
        requirement: issue.requirement.is_some(),
        fix,
    }
}

/// Says what Not Needed does, on the button.
fn tooltip_not_needed<'a>(button: button::Button<'a, Message>, name: &str) -> Element<'a, Message> {
    iced::widget::tooltip(
        button,
        container(text(tf!("Stop treating “{name}” as required", name = name)).size(12)).padding([6, 10]),
        iced::widget::tooltip::Position::Left,
    )
    .into()
}

fn issue_card<'a>(problem: Problem<'a>, p: &'a Palette) -> Element<'a, Message> {
    let (glyph, col): (&'static [u8], Rgb) = match (problem.requirement, problem.severity) {
        (true, _) => (icons::WARNING, p.error),
        (false, Severity::Warning) => (icons::WARNING, p.warning),
        (false, Severity::Info) => (icons::INFO, p.muted),
    };
    let mut line = row![icon(glyph, 18, col), text(problem.message).size(13).width(Fill)]
        .spacing(12)
        .align_y(iced::Center);
    if let Some(fix) = problem.fix {
        line = line.push(fix);
    }
    container(line)
        .padding([12, 16])
        .width(Fill)
        .style(move |_| surface(p.container_high, p.on_window, RADIUS_MD))
        .into()
}

#[cfg(test)]
mod tests {
    use drukhal_core::mods::{Descriptor, Required};

    use super::*;

    fn named(name: &str, remote: Option<u64>) -> Mod {
        Mod {
            id: format!("mod/{name}.mod"),
            descriptor: Descriptor {
                name: name.into(),
                remote_file_id: remote,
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
    fn needs_say_whether_each_dependency_and_requirement_is_there() {
        let mut wants = named("Wants", None);
        wants.descriptor.dependencies = vec![" core ".to_owned(), "Gone".to_owned()];
        wants.requires = vec![
            Required {
                steam_id: 7,
                name: "Library".to_owned(),
            },
            Required {
                steam_id: 8,
                name: "CORE".to_owned(),
            },
        ];
        let mods = vec![wants.clone(), named("Core", None), named("Library", Some(7))];

        let found = needs(&mods, &[0, 1], &wants);

        assert_eq!(
            found,
            [
                ("core".to_owned(), Need::Enabled),
                ("Gone".to_owned(), Need::Missing),
                ("Library".to_owned(), Need::Disabled)
            ]
        );
    }
}
