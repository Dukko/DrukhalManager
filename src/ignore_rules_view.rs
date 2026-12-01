//! The ignore rules editor and rule builder, opened from the Conflicts page.
//!
//! The editor shows the rules in words with how many conflicts each one
//! decides, and can reveal the raw text behind "Edit as Text". The builder
//! makes a `won by` rule from a folder and a mod picked from lists, showing
//! which conflicts it would hide before adding it. Parsing and matching
//! stay in `drukhal_core::merge::ignore_rules`; this module only edits the
//! text and draws what the rules do.

use std::collections::{BTreeMap, BTreeSet};

use drukhal_core::merge::ignore_rules::{self, Rules, Shown};
use drukhal_core::merge::scan::{self, Analysis};
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, text_editor, toggler};
use iced::{Background, Color, Element, Fill, FillPortion, Shadow, Task, Vector};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, c, ghost, icon, icons, pill, surface};

/// The most conflicts either builder preview lists; its count covers them all.
const PREVIEW_ROWS: usize = 60;

/// What a sheet is doing. The editor and the builder are separate: the
/// builder can be opened from the editor, in which case its rule is appended
/// to the draft rather than saved straight away.
pub struct State {
    editor: Option<Editor>,
    builder: Option<Builder>,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The raw text changed.
    Edit(text_editor::Action),
    AsText(bool),
    HideDependencies(bool),
    /// Remove the rule on this line, from 0.
    RemoveLine(usize),
    /// Open the builder from the editor.
    AddRule,
    Save,
    CloseEditor,
    /// Pick a folder or a mod in the builder.
    Folder(usize),
    Mod(usize),
    ConfirmRule,
    CloseBuilder,
}

/// The rules as text, with what they currently decide. Counts are worked
/// out when the text changes, not on every frame.
struct Editor {
    text: text_editor::Content,
    as_text: bool,
    hide_dependencies: bool,
    decided: BTreeMap<usize, usize>,
    hidden: usize,
    total: usize,
    dependencies: usize,
    /// Rules that name mods which aren't in the last scan.
    issues: BTreeMap<usize, String>,
}

impl Editor {
    fn new(library: &Library, analysis: &Analysis) -> Self {
        let mut editor = Self {
            text: text_editor::Content::with_text(&library.settings.ignore_rules),
            as_text: false,
            hide_dependencies: !library.settings.show_dependency_conflicts,
            decided: BTreeMap::new(),
            hidden: 0,
            total: analysis.report.files.len() + analysis.report.objects.len(),
            dependencies: analysis.report.files.iter().filter(|c| c.builds_on_dependencies(&analysis.depends_on)).count()
                + analysis
                    .report
                    .objects
                    .iter()
                    .filter(|c| c.builds_on_dependencies(&analysis.depends_on))
                    .count(),
            issues: BTreeMap::new(),
        };
        editor.recheck(analysis);
        editor
    }

    fn set_text(&mut self, text: String, analysis: &Analysis) {
        self.text = text_editor::Content::with_text(&text);
        self.recheck(analysis);
    }

    /// Parses with the core parser and says what each line decides, and
    /// which lines name mods the scan doesn't know.
    fn recheck(&mut self, analysis: &Analysis) {
        let text = self.text.text();
        let rules = Rules::parse(&text);
        self.decided.clear();
        self.hidden = 0;
        let decisions = analysis
            .report
            .files
            .iter()
            .map(|c| rules.deciding_file(c, &analysis.names))
            .chain(analysis.report.objects.iter().map(|c| rules.deciding_object(c, &analysis.names)));
        for (line, hides) in decisions.flatten() {
            *self.decided.entry(line).or_default() += 1;
            self.hidden += usize::from(hides);
        }
        self.issues.clear();
        let names: BTreeSet<String> = analysis.names.iter().map(|name| name.to_lowercase()).collect();
        for shown in rules.shown() {
            let unknown: Vec<&str> = shown
                .mods
                .iter()
                .chain(shown.winner.iter())
                .filter(|name| !names.contains(&name.to_lowercase()))
                .map(String::as_str)
                .collect();
            if !unknown.is_empty() {
                self.issues.insert(shown.line, tf!("{mods} isn't enabled", mods = unknown.join(", ")));
            }
        }
    }

    fn view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let source = self.text.text();
        let rules = Rules::parse(&source);
        let mut rows: Vec<Element<'a, Message>> = Vec::new();
        for shown in rules.shown() {
            let decided = self.decided.get(&shown.line).copied().unwrap_or(0);
            let effect = effect(decided, shown.hides);
            let mut detail = tf!("{condition} · {effect}", condition = condition(shown), effect = effect);
            if let Some(issue) = self.issues.get(&shown.line) {
                detail.push_str(" · ");
                detail.push_str(issue);
            }
            let (glyph, tone) = if shown.hides { (icons::HIDE, p.muted) } else { (icons::REVEAL, p.success) };
            let line = row![
                text((shown.line + 1).to_string()).font(MONO).size(12).color(c(p.muted)).width(24),
                icon(glyph, 16, tone),
                column![text(shown.pattern.clone()).font(MONO).size(14), text(detail).size(12).color(c(p.muted))]
                    .spacing(2)
                    .width(Fill),
                button(icon(icons::TRASH, 16, p.muted))
                    .padding(8)
                    .on_press(Message::RemoveLine(shown.line))
                    .style(move |_, s| ghost(p.muted, s)),
            ]
            .spacing(10)
            .align_y(iced::Center);
            let line = container(line).padding([8, 10]).width(Fill).style(move |_| {
                if decided == 0 {
                    container::Style {
                        text_color: Some(c(p.muted)),
                        ..surface(p.container, p.on_window, 28.0)
                    }
                } else {
                    surface(p.container, p.on_window, 28.0)
                }
            });
            rows.push(line.into());
        }
        if rules.is_empty() {
            rows.push(text(t!("No rules yet")).size(13).color(c(p.muted)).into());
            rows.push(
                text(t!(
                    "Add a rule to hide the conflicts in a folder that one mod wins, such as a merger that's meant to override them."
                ))
                .size(12)
                .color(c(p.muted))
                .into(),
            );
        }
        let summary = if self.hidden == 0 {
            t!("Hides no conflicts")
        } else {
            tf!(
                "Hides {hidden} of {total}",
                hidden = self.hidden,
                total = tnf!("{count} conflict", "{count} conflicts", count = self.total)
            )
        };
        let add = button(
            row![icon(icons::ADD, 16, p.on_accent), text(t!("Add Rule…")).size(13).color(c(p.on_accent))]
                .spacing(6)
                .align_y(iced::Center),
        )
        .padding([8, 14])
        .on_press(Message::AddRule)
        .style(move |_, s| pill(p.accent, p.on_accent, s));
        let as_text = button(text(if self.as_text { t!("Show Rules") } else { t!("Edit as Text") }).size(13))
            .padding([8, 14])
            .on_press(Message::AsText(!self.as_text))
            .style(move |_, s| {
                if self.as_text {
                    pill(p.secondary, p.on_window, s)
                } else {
                    ghost(p.on_window, s)
                }
            });
        let guide = if self.as_text {
            let editor = container(
                text_editor(&self.text)
                    .on_action(Message::Edit)
                    .placeholder(t!("# For example:\ngfx/**\nlocalisation/*\n!gfx/portraits/**"))
                    .font(MONO)
                    .size(13)
                    .padding([10, 12])
                    .height(160)
                    .style(move |_, _| palette_editor(p)),
            )
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 28.0));
            column![
                text(t!("One rule per line. A file override matches by its path, an object conflict by its folder and name (common/buildings/building_lab), or by its files when they all match.\n* matches within a folder, ** across folders, and a folder alone matches everything in it. Add | won by Mod A to apply a rule only while Mod A's version is the one the game uses, or | Mod A | Mod B to apply it only when exactly those mods conflict. Start a line with ! to show conflicts again, or # for a comment. Later lines win.")).size(12).color(c(p.muted)),
                editor,
            ]
            .spacing(8)
        } else {
            column![]
        };
        let dependency = row![
            column![
                text(t!("Hide Conflicts With Dependencies")).size(14),
                text(tnf!(
                    "Patches and submods are meant to override the mods they depend on. This hides {count} conflict.",
                    "Patches and submods are meant to override the mods they depend on. This hides {count} conflicts.",
                    count = self.dependencies
                ))
                .size(12)
                .color(c(p.muted)),
            ]
            .spacing(2)
            .width(Fill),
            toggler(self.hide_dependencies).on_toggle(Message::HideDependencies).size(18),
        ]
        .spacing(16)
        .align_y(iced::Center);
        let body = column![
            row![text(summary).size(13).color(c(p.muted)), space().width(Fill), add, as_text]
                .spacing(8)
                .align_y(iced::Center),
            toggler_card(p, dependency.into()),
            column(rows).spacing(6),
            guide,
            row![
                space().width(Fill),
                button(text(t!("Cancel")).size(14))
                    .padding([10, 18])
                    .on_press(Message::CloseEditor)
                    .style(move |_, s| ghost(p.on_window, s)),
                button(text(t!("Save")).size(14))
                    .padding([10, 18])
                    .on_press(Message::Save)
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
            ]
            .spacing(8),
        ]
        .spacing(14);
        sheet(p, t!("Ignore Rules"), body.into(), Message::CloseEditor)
    }
}

/// One row in the builder's preview: a conflict's name and why the rule
/// affects it.
struct PreviewRow {
    name: String,
    detail: String,
}

struct Builder {
    folders: Vec<String>,
    folder: usize,
    /// The mods that win something in the folder, most wins first, by
    /// scanned position.
    mods: Vec<usize>,
    labels: Vec<String>,
    picked: usize,
    preferred: Option<usize>,
    line: Option<String>,
    hides: Vec<PreviewRow>,
    stays: Vec<PreviewRow>,
    from_editor: bool,
}

impl Builder {
    fn new(analysis: &Analysis, folder: Option<&str>, preferred: Option<usize>, from_editor: bool) -> Option<Self> {
        let folders = conflict_folders(analysis);
        if folders.is_empty() {
            return None;
        }
        let start = folder
            .and_then(|f| folders.iter().position(|name| name.eq_ignore_ascii_case(f.trim_matches('/'))))
            .unwrap_or(0);
        let mut builder = Self {
            folders,
            folder: start,
            mods: Vec::new(),
            labels: Vec::new(),
            picked: 0,
            preferred,
            line: None,
            hides: Vec::new(),
            stays: Vec::new(),
            from_editor,
        };
        builder.rank_mods(analysis);
        Some(builder)
    }

    /// Lists the mods that win conflicts in the chosen folder, most wins
    /// first, keeping the one picked before if it's still there.
    fn rank_mods(&mut self, analysis: &Analysis) {
        let folder = self.folders.get(self.folder).map_or("", String::as_str);
        let mut wins: BTreeMap<usize, usize> = BTreeMap::new();
        for conflict in in_folder(analysis, folder) {
            if let Some(winner) = conflict.winner {
                *wins.entry(winner).or_default() += 1;
            }
        }
        let mut ranked: Vec<(usize, usize)> = wins.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        self.picked = self.preferred.and_then(|p| ranked.iter().position(|(m, _)| *m == p)).unwrap_or(0);
        self.labels = ranked
            .iter()
            .map(|&(position, count)| {
                tnf!(
                    "{mod_name} (wins {count})",
                    "{mod_name} (wins {count})",
                    count = count,
                    mod_name = analysis.name(position)
                )
            })
            .collect();
        self.mods = ranked.into_iter().map(|(position, _)| position).collect();
        self.refresh(analysis);
    }

    fn choose_mod(&mut self, analysis: &Analysis, picked: usize) {
        self.picked = picked.min(self.mods.len().saturating_sub(1));
        if let Some(&position) = self.mods.get(self.picked) {
            self.preferred = Some(position);
        }
        self.refresh(analysis);
    }

    /// Works out the rule and the two preview lists for the current picks.
    fn refresh(&mut self, analysis: &Analysis) {
        self.hides.clear();
        self.stays.clear();
        self.line = None;
        let (Some(folder), Some(&winner)) = (self.folders.get(self.folder), self.mods.get(self.picked)) else {
            return;
        };
        self.line = Some(ignore_rules::won_by(folder, analysis.name(winner)));
        let others = |conflict: &Listed| {
            conflict
                .mods
                .iter()
                .filter(|&&p| p != winner)
                .map(|&p| analysis.name(p))
                .collect::<Vec<_>>()
                .join(", ")
        };
        for conflict in in_folder(analysis, folder) {
            if conflict.winner == Some(winner) {
                let detail = tf!("Wins over {mods}", mods = others(&conflict));
                self.hides.push(PreviewRow { name: conflict.name, detail });
            } else if conflict.mods.contains(&winner) {
                self.stays.push(PreviewRow {
                    name: conflict.name,
                    detail: tf!("{mod_name} wins", mod_name = conflict.winner.map_or("", |w| analysis.name(w))),
                });
            }
        }
    }

    fn view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let choices = |title: String, items: &[String], selected: usize, message: fn(usize) -> Message| -> Element<'a, Message> {
            let buttons = column(items.iter().enumerate().map(|(i, label)| {
                button(text(label.clone()).size(13))
                    .width(Fill)
                    .padding([7, 12])
                    .on_press(message(i))
                    .style(move |_, s| {
                        if i == selected {
                            pill(p.secondary, p.on_window, s)
                        } else {
                            ghost(p.on_window, s)
                        }
                    })
                    .into()
            }))
            .spacing(2);
            column![
                text(title).size(13).color(c(p.muted)),
                container(scrollable(buttons).height(130))
                    .width(Fill)
                    .style(move |_| surface(p.container, p.on_window, 28.0)),
            ]
            .spacing(6)
            .into()
        };
        let rows = |rows: &'a [PreviewRow]| -> Element<'a, Message> {
            if rows.is_empty() {
                return text(t!("None")).size(12).color(c(p.muted)).into();
            }
            let list = column(rows.iter().take(PREVIEW_ROWS).map(|row| {
                container(column![text(row.name.clone()).size(13), text(row.detail.clone()).size(11).color(c(p.muted))].spacing(2))
                    .padding([8, 10])
                    .width(Fill)
                    .style(move |_| surface(p.container, p.on_window, 20.0))
                    .into()
            }))
            .spacing(4);
            let mut list: Element<'a, Message> = scrollable(list).height(150).into();
            if rows.len() > PREVIEW_ROWS {
                let mut both = column![list];
                both = both.push(
                    text(tnf!("And {count} more", "And {count} more", count = rows.len() - PREVIEW_ROWS))
                        .size(12)
                        .color(c(p.muted)),
                );
                list = both.into();
            }
            list
        };
        let rule = match &self.line {
            Some(line) => text(line.clone()).font(MONO).size(14),
            None => text(t!("Pick a mod that wins a conflict in this folder")).size(13).color(c(p.muted)),
        };
        let body = column![
            row![
                container(choices(t!("Folder"), &self.folders, self.folder, Message::Folder)).width(FillPortion(1)),
                container(choices(
                    tf!(
                        "Mod · {hint}",
                        hint = t!("The rule hides a conflict while this mod's version is the one the game uses")
                    ),
                    &self.labels,
                    self.picked,
                    Message::Mod
                ))
                .width(FillPortion(1)),
            ]
            .spacing(12),
            container(rule)
                .padding([8, 12])
                .width(Fill)
                .style(move |_| surface(p.container, p.on_window, 28.0)),
            text(tnf!("Hides {count} conflict", "Hides {count} conflicts", count = self.hides.len())).size(15),
            rows(&self.hides),
            column![
                text(tnf!(
                    "Still Shown: {count} Conflict",
                    "Still Shown: {count} Conflicts",
                    count = self.stays.len()
                ))
                .size(15),
                text(t!("Another mod's version is used here, so the rule leaves these shown."))
                    .size(12)
                    .color(c(p.muted)),
                rows(&self.stays),
            ]
            .spacing(6),
            row![
                space().width(Fill),
                button(text(t!("Cancel")).size(14))
                    .padding([10, 18])
                    .on_press(Message::CloseBuilder)
                    .style(move |_, s| ghost(p.on_window, s)),
                button(text(t!("Add Rule")).size(14))
                    .padding([10, 18])
                    .on_press_maybe(self.line.is_some().then_some(Message::ConfirmRule))
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
            ]
            .spacing(8),
        ]
        .spacing(12);
        sheet(p, t!("Add Ignore Rule"), body.into(), Message::CloseBuilder)
    }
}

impl State {
    pub fn new() -> Self {
        Self { editor: None, builder: None }
    }

    pub fn has_sheet(&self) -> bool {
        self.editor.is_some() || self.builder.is_some()
    }

    /// Whether the raw rules field has the keyboard's attention.
    pub fn takes_text_input(&self) -> bool {
        self.editor.as_ref().is_some_and(|editor| editor.as_text)
    }

    pub fn close_sheet(&mut self) {
        if self.builder.take().is_some() {
            return;
        }
        self.editor = None;
    }

    pub fn open_editor(&mut self, library: &Library, analysis: &Analysis) {
        self.builder = None;
        self.editor = Some(Editor::new(library, analysis));
    }

    /// Opens the builder over a folder and the mod that wins it, if known.
    /// When the editor is open the new rule goes into its draft instead of
    /// being saved straight away.
    pub fn open_builder(&mut self, analysis: &Analysis, folder: Option<&str>, position: Option<usize>) {
        let from_editor = self.editor.is_some();
        self.builder = Builder::new(analysis, folder, position, from_editor);
    }

    pub fn update(&mut self, library: &mut Library, analysis: Option<&Analysis>, message: Message) -> (Task<Message>, Option<(String, bool)>) {
        let mut notice = None;
        match message {
            Message::Edit(action) => {
                if let (Some(editor), Some(analysis)) = (&mut self.editor, analysis) {
                    editor.text.perform(action);
                    editor.recheck(analysis);
                }
            }
            Message::AsText(as_text) => {
                if let Some(editor) = &mut self.editor {
                    editor.as_text = as_text;
                }
            }
            Message::HideDependencies(hide) => {
                if let Some(editor) = &mut self.editor {
                    editor.hide_dependencies = hide;
                }
            }
            Message::RemoveLine(line) => {
                if let (Some(editor), Some(analysis)) = (&mut self.editor, analysis) {
                    editor.set_text(remove_line(&editor.text.text(), line), analysis);
                }
            }
            Message::AddRule => {
                if let Some(analysis) = analysis {
                    self.open_builder(analysis, None, None);
                }
            }
            Message::Save => {
                let Some(editor) = &self.editor else { return (Task::none(), None) };
                let previous = (library.settings.ignore_rules.clone(), library.settings.show_dependency_conflicts);
                library.settings.ignore_rules = editor.text.text().trim_end().to_owned();
                library.settings.show_dependency_conflicts = !editor.hide_dependencies;
                match library.save_settings() {
                    Ok(()) => {
                        self.editor = None;
                        self.builder = None;
                        notice = Some((t!("Ignore rules saved"), false));
                    }
                    Err(e) => {
                        library.settings.ignore_rules = previous.0;
                        library.settings.show_dependency_conflicts = previous.1;
                        notice = Some((e, true));
                    }
                }
            }
            Message::CloseEditor => {
                self.editor = None;
                self.builder = None;
            }
            Message::Folder(folder) => {
                if let (Some(builder), Some(analysis)) = (&mut self.builder, analysis)
                    && folder < builder.folders.len()
                {
                    builder.folder = folder;
                    builder.rank_mods(analysis);
                }
            }
            Message::Mod(picked) => {
                if let (Some(builder), Some(analysis)) = (&mut self.builder, analysis) {
                    builder.choose_mod(analysis, picked);
                }
            }
            Message::ConfirmRule => {
                let Some(builder) = self.builder.take() else { return (Task::none(), None) };
                let Some(line) = builder.line.clone() else {
                    self.builder = Some(builder);
                    return (Task::none(), None);
                };
                if builder.from_editor {
                    if let (Some(editor), Some(analysis)) = (&mut self.editor, analysis) {
                        editor.set_text(with_line(&editor.text.text(), &line), analysis);
                        notice = Some((t!("Rule added to the draft"), false));
                    }
                } else if library.settings.ignore_rules.lines().any(|existing| existing.trim() == line) {
                    notice = Some((t!("That rule is already there"), false));
                } else {
                    match library.ignore(None, Some(line)) {
                        Ok(()) => notice = Some((t!("Rule added"), false)),
                        Err(e) => {
                            self.builder = Some(builder);
                            notice = Some((e, true));
                        }
                    }
                }
            }
            Message::CloseBuilder => self.builder = None,
        }
        (Task::none(), notice)
    }

    /// The editor or builder sheet, drawn over the page.
    pub fn overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        self.builder.as_ref().map(|b| b.view(p)).or_else(|| self.editor.as_ref().map(|e| e.view(p)))
    }
}

/// `rules` with `line` added at the end, on a line of its own.
fn with_line(rules: &str, line: &str) -> String {
    let rules = rules.trim_end();
    if rules.is_empty() { line.to_owned() } else { format!("{rules}\n{line}") }
}

/// Removes line `line` (from 0) from the rules text.
fn remove_line(text: &str, line: usize) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    if line >= lines.len() {
        return text.to_owned();
    }
    lines.remove(line);
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Why a rule applies, in words.
fn condition(shown: &Shown) -> String {
    match (&shown.winner, shown.mods.is_empty()) {
        (Some(winner), true) => tf!("Where {mod_name} wins", mod_name = winner),
        (Some(winner), false) => tf!(
            "Where {mod_name} wins, and only {mods} conflict",
            mod_name = winner,
            mods = shown.mods.join(", ")
        ),
        (None, false) => tf!("Only when exactly {mods} conflict", mods = shown.mods.join(", ")),
        (None, true) => t!("Everything that matches"),
    }
}

/// How many conflicts a rule decides, in words.
fn effect(count: usize, hides: bool) -> String {
    match (count, hides) {
        (0, _) => t!("matches no conflicts"),
        (n, true) => tnf!("hides {count} conflict", "hides {count} conflicts", count = n),
        (n, false) => tnf!("shows {count} conflict again", "shows {count} conflicts again", count = n),
    }
}

/// The folders that have conflicts, sorted: object folders and the folders
/// of overridden files, without the root.
fn conflict_folders(analysis: &Analysis) -> Vec<String> {
    let report = &analysis.report;
    let mut folders: Vec<String> = report
        .objects
        .iter()
        .map(|c| c.category.clone())
        .chain(report.files.iter().map(|c| scan::file_folder(&c.path).to_owned()))
        .filter(|folder| !folder.is_empty())
        .collect();
    folders.sort_unstable();
    folders.dedup();
    folders
}

/// A conflict as the builder lists it: its name, the winning mod's scanned
/// position, and every mod in it.
struct Listed {
    name: String,
    winner: Option<usize>,
    mods: Vec<usize>,
}

/// The conflicts a rule for `folder` alone matches, whoever wins.
fn in_folder(analysis: &Analysis, folder: &str) -> Vec<Listed> {
    let rules = Rules::parse(folder);
    let report = &analysis.report;
    let objects = report
        .objects
        .iter()
        .filter(|c| rules.hiding_object(c, &analysis.names).is_some())
        .map(|c| Listed {
            name: c.key.clone(),
            winner: c.winner().map(|(i, _)| c.definitions[i].mod_position),
            mods: c.definitions.iter().map(|d| d.mod_position).collect(),
        });
    let files = report.files.iter().filter(|c| rules.hiding_file(c, &analysis.names).is_some()).map(|c| Listed {
        name: c.path.rsplit('/').next().unwrap_or(&c.path).to_owned(),
        winner: c.mods.last().copied(),
        mods: c.mods.clone(),
    });
    objects.chain(files).collect()
}

/// A card over a scrim, like the other sheets in the app.
fn sheet<'a>(p: &'a Palette, title: String, body: Element<'a, Message>, close: Message) -> Element<'a, Message> {
    let card = container(column![text(title).size(20), scrollable(body).height(Fill)].spacing(14))
        .padding(22)
        .width(740)
        .max_height(680)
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
    .on_press(close);
    stack![scrim, container(opaque(card)).center(Fill)].into()
}

/// A card with one switch in it, for the dependency option.
fn toggler_card<'a>(p: &'a Palette, content: Element<'a, Message>) -> Element<'a, Message> {
    container(content)
        .padding([12, 16])
        .width(Fill)
        .style(move |_| surface(p.container, p.on_window, 28.0))
        .into()
}

/// The raw rules field's colours, to match the app's other text fields.
fn palette_editor(p: &Palette) -> text_editor::Style {
    text_editor::Style {
        background: Background::Color(c(p.container)),
        border: iced::Border {
            radius: 20.0.into(),
            width: 0.0,
            color: c(p.outline),
        },
        placeholder: c(p.muted),
        value: c(p.on_window),
        selection: c(p.secondary),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_lines_after_the_last_rule() {
        assert_eq!(with_line("", "a"), "a");
        assert_eq!(with_line("x\n\n", "a"), "x\na");
    }

    #[test]
    fn removes_the_right_line() {
        assert_eq!(remove_line("a\nb\nc", 1), "a\nc\n");
        assert_eq!(remove_line("a\nb\n", 1), "a\n");
        assert_eq!(remove_line("a\nb", 9), "a\nb");
    }
}
