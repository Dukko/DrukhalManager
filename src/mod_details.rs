//! The details pane beside the load order: a mod's thumbnail, versions,
//! problems, the name and note the user gave it, and the quick actions.

use drukhal_core::mods::checks::{Issue, Severity};
use drukhal_core::mods::{self, Source};
use iced::widget::{button, column, container, row, rule, scrollable, space, text, text_editor, text_input};
use iced::{Element, Fill, Length};

use crate::library::Library;
use crate::palette::{Palette, Rgb};
use crate::style::{DISPLAY, c, field, ghost, icon, icons, pill, surface};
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
}

/// The mod's own name, without the player's alias.
fn real_name(library: &Library, i: usize) -> &str {
    mods::display_name(library.mod_at(i))
}

pub fn inspector<'a>(
    library: &'a Library,
    thumbnails: &mut thumbnails::Cache,
    p: &'a Palette,
    selected: Option<usize>,
    alias: &'a str,
    note: &'a text_editor::Content,
) -> Element<'a, Message> {
    let Some(i) = selected.filter(|&i| i < library.state.mods.len()) else {
        return container(text(t!("Pick a mod to see it here.")).size(14).color(c(p.muted))).padding(20).width(Length::FillPortion(2)).height(Fill).style(move |_| surface(p.container, p.on_window, 24.0)).into();
    };
    let m = library.mod_at(i);
    let pos = library.state.enabled.iter().position(|&e| e == i);
    let fact = |value: String, label: String| column![text(value).size(18), text(label).size(12).color(c(p.muted))].spacing(2).width(Fill);
    let issues = library.issues.get(&i).map(Vec::as_slice).unwrap_or_default();
    let mut problems = column![].spacing(6);
    for issue in issues {
        problems = problems.push(issue_card(issue, p));
    }
    if let Some(error) = &m.error {
        problems = problems.push(issue_card(&Issue { severity: Severity::Warning, message: error.clone(), fixed_by_sorting: false, requirement: None }, p));
    }
    if issues.is_empty() && m.error.is_none() {
        problems = problems.push(text(t!("Nothing to look at.")).size(13).color(c(p.muted)));
    }
    let tags = m.descriptor.tags.join(" · ");
    let subtitle = if tags.is_empty() { m.id.clone() } else { tags };
    let quiet = |label: String, glyph: &'static [u8], msg: Option<Message>| {
        button(row![icon(glyph, 16, p.on_window), text(label).size(13)].spacing(6).align_y(iced::Center)).padding([8, 14]).on_press_maybe(msg).style(move |_, s| pill(p.container_high, p.on_window, s))
    };
    let alias_hint = if m.descriptor.name.trim().is_empty() { t!("Name, as the mod doesn't give one") } else { tf!("Name shown instead of “{name}”", name = real_name(library, i)) };
    let alias_saved = !alias.is_empty();
    let actions = row![
        quiet(t!("Up"), icons::UP, pos.filter(|&p| p > 0).map(|_| Message::Up)),
        quiet(t!("Down"), icons::DOWN_ARROW, pos.filter(|&p| p + 1 < library.state.enabled.len()).map(|_| Message::Down)),
        quiet(t!("Folder"), icons::FOLDER, m.content.is_some().then_some(Message::Folder)),
        quiet(t!("Workshop"), icons::LINK, m.descriptor.remote_file_id.map(|_| Message::Workshop)),
        space().width(Fill),
        button(text(if alias_saved { t!("Save name") } else { t!("Use the mod's name") }).size(12)).padding([8, 12]).on_press(Message::SaveAlias).style(move |_, s| pill(p.secondary, p.on_window, s)),
    ]
    .spacing(8);
    container(
        column![
            row![
                thumbnails.widget(m, 80, p),
                column![
                    text(if m.source == Source::Workshop { t!("WORKSHOP") } else { t!("LOCAL") }).size(11).color(c(p.accent)),
                    text(library.settings.aliases.get(&m.id).map_or_else(|| real_name(library, i), String::as_str)).font(DISPLAY).size(26),
                    text(subtitle).size(12).color(c(p.muted)),
                ]
                .spacing(2)
                .width(Fill),
            ]
            .spacing(14)
            .align_y(iced::Center),
            rule::horizontal(1).style(move |_| rule::Style { color: c(p.outline.mix(p.window, 0.5)), radius: 0.0.into(), fill_mode: rule::FillMode::Full, snap: true }),
            row![
                fact(m.descriptor.game_version().to_owned(), t!("game version")),
                fact(if m.descriptor.version.is_empty() { "–".to_owned() } else { m.descriptor.version.clone() }, t!("mod version")),
                fact(pos.map_or_else(|| "–".to_owned(), |pos| format!("#{}", pos + 1)), t!("in load order")),
            ]
            .spacing(12),
            text(t!("Your name for it")).size(13).color(c(p.muted)),
            row![
                text_input(&alias_hint, alias).id(ALIAS_INPUT).on_input(Message::Alias).on_submit(Message::SaveAlias).padding([8, 12]).width(Fill).style(move |_, _| field(p, 10.0, false)),
                button(text(if alias_saved { t!("Clear") } else { t!("Mod's name") }).size(12)).padding([8, 12]).on_press(Message::ClearAlias).style(move |_, s| ghost(p.muted, s)),
            ]
            .spacing(6)
            .align_y(iced::Center),
            text(t!("Notes on this mod")).size(13).color(c(p.muted)),
            container(text_editor(note).id(NOTE_INPUT).on_action(Message::Note).padding(8).height(90).style(move |_, _| text_editor_style(p))).width(Fill).style(move |_| surface(p.container, p.on_window, 10.0)),
            row![
                button(text(t!("Save note")).size(12)).padding([6, 12]).on_press(Message::SaveNote).style(move |_, s| pill(p.container_high, p.on_window, s)),
                button(text(t!("Remove note")).size(12)).padding([6, 12]).on_press(Message::RemoveNote).style(move |_, s| ghost(p.muted, s)),
            ]
            .spacing(6),
            text(t!("To look at")).size(15),
            scrollable(problems).height(Fill),
            actions,
        ]
        .spacing(10),
    )
    .width(Length::FillPortion(2))
    .height(Fill)
    .padding(20)
    .style(move |_| surface(p.container, p.on_window, 24.0))
    .into()
}

/// The note editor's colours, so it reads as a field rather than a widget
/// theme of its own.
fn text_editor_style(p: &Palette) -> text_editor::Style {
    text_editor::Style {
        background: iced::Background::Color(c(p.container)),
        border: iced::Border { radius: 10.0.into(), width: 0.0, color: c(p.outline) },
        placeholder: c(p.muted),
        value: c(p.on_window),
        selection: c(p.secondary),
    }
}

fn issue_card<'a>(issue: &Issue, p: &'a Palette) -> Element<'a, Message> {
    let (glyph, col): (&'static [u8], Rgb) = match (issue.requirement.is_some(), issue.severity) {
        (true, _) => (icons::WARNING, p.error),
        (false, Severity::Warning) => (icons::WARNING, p.warning),
        (false, Severity::Info) => (icons::INFO, p.muted),
    };
    container(row![icon(glyph, 18, col), text(issue.message.clone()).size(13)].spacing(12).align_y(iced::Center))
        .padding([10, 14])
        .width(Fill)
        .style(move |_| surface(p.container_high, p.on_window, 14.0))
        .into()
}
