//! Objects the last game update changed that enabled mods still replace:
//! the mod keeps loading its own copy, so the game's changes to them are
//! silently lost. Each can be brought up to date with AI, kept as it is, and
//! saved to the merged patch; the versions can be compared side by side.
//!
//! The list comes from `merge::base_game`: a snapshot of the game's objects
//! is taken on every scan, so the first scan after an update can compare the
//! new objects with the previous ones.

use std::path::PathBuf;
use std::sync::Arc;

use drukhal_core::merge::ai::{self, Versions};
use drukhal_core::merge::base_game::{self, Behind, Saved};
use drukhal_core::merge::patch::{Merge, Print, VANILLA};
use drukhal_core::merge::scan::Analysis;
use drukhal_core::merge::source::Source;
use drukhal_core::merge::vocabulary;
use drukhal_core::{diagnostics, merge_dialog};
use iced::widget::{button, column, container, row, scrollable, space, text, text_editor};
use iced::{Border, Element, Fill, Length, Task};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, alpha, c, chip, filled_chip, ghost, icon, icons, pill, surface};
use crate::tool_ui::{code_pane, note, placeholder};

/// Everything the view needs from a scan, worked out off the UI thread.
#[derive(Debug, Default)]
pub struct Data {
    pub revision: u64,
    pub names: Vec<String>,
    pub ids: Vec<String>,
    pub roots: Vec<Option<PathBuf>>,
    pub behind: Vec<Behind>,
    /// The game versions compared: the one the mods were written against,
    /// and the installed one.
    pub versions: Option<(String, String)>,
    /// Objects skipped because the mod's file couldn't be read.
    pub unreadable: usize,
}

pub struct State {
    data: Option<Arc<Data>>,
    loading: bool,
    selected: usize,
    /// The mod's copy of the selected object, as it is on disk now.
    mod_text: Option<String>,
    /// The editable updated copy.
    editor: Option<text_editor::Content>,
    notes: String,
    warnings: Vec<String>,
    error: Option<String>,
    busy: bool,
    /// Compare the base game's own versions instead of the mod's copy with
    /// the updated one.
    show_game_changes: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Arc<Data>),
    Select(usize),
    UpdateAi,
    AiDone(usize, Result<AiDone, String>),
    UseModVersion,
    UseGameVersion,
    EditorAction(text_editor::Action),
    Save,
    /// Save the mod's copy unchanged as the resolution.
    KeepAsIs,
    ToggleGameChanges,
}

/// What one AI update produced.
#[derive(Debug, Clone)]
pub struct AiDone {
    script: String,
    notes: String,
    warnings: Vec<String>,
}

pub type Notice = Option<(String, bool)>;

impl State {
    pub fn new() -> Self {
        Self {
            data: None,
            loading: false,
            selected: 0,
            mod_text: None,
            editor: None,
            notes: String::new(),
            warnings: Vec::new(),
            error: None,
            busy: false,
            show_game_changes: false,
        }
    }

    /// Forgets what was scanned; the next time the tool is opened it reads
    /// the game and the mods again.
    pub fn reset(&mut self) {
        self.data = None;
        self.loading = false;
        self.selected = 0;
        self.mod_text = None;
        self.editor = None;
        self.notes.clear();
        self.warnings.clear();
        self.error = None;
        self.busy = false;
        self.show_game_changes = false;
    }

    /// Compares the game's saved objects with the ones on disk, in the
    /// background. Does nothing when this scan's result is already shown.
    pub fn load(&mut self, library: &Library, analysis: &Arc<Analysis>) -> Task<Message> {
        if self.loading || self.data.as_ref().is_some_and(|d| d.revision == analysis.revision) {
            return Task::none();
        }
        self.loading = true;
        let analysis = analysis.clone();
        let game_dir = library.game_dir();
        let version = library.game_version().map(str::to_owned);
        Task::perform(
            async move { tokio::task::spawn_blocking(move || build(&analysis, game_dir, version)).await.ok() },
            |data| Message::Loaded(Arc::new(data.unwrap_or_default())),
        )
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Notice) {
        let mut notice = None;
        let task = match message {
            Message::Loaded(data) => {
                self.loading = false;
                self.selected = self.selected.min(data.behind.len().saturating_sub(1));
                self.data = Some(data);
                self.prepare(library);
                Task::none()
            }
            Message::Select(i) => {
                self.selected = i;
                self.prepare(library);
                Task::none()
            }
            Message::ToggleGameChanges => {
                self.show_game_changes = !self.show_game_changes;
                Task::none()
            }
            Message::UseModVersion => {
                if let Some(text) = &self.mod_text {
                    self.editor = Some(text_editor::Content::with_text(text));
                }
                Task::none()
            }
            Message::UseGameVersion => {
                if let Some(now) = self.current().and_then(|(_, b)| b.now.as_ref()) {
                    self.editor = Some(text_editor::Content::with_text(&now.text));
                }
                Task::none()
            }
            Message::EditorAction(action) => {
                if let Some(editor) = &mut self.editor {
                    editor.perform(action);
                }
                Task::none()
            }
            Message::UpdateAi => self.update_ai(library),
            Message::AiDone(index, result) => {
                self.busy = false;
                if index == self.selected {
                    match result {
                        Ok(done) => {
                            self.notes = done.notes;
                            self.warnings = done.warnings;
                            self.error = None;
                            self.editor = Some(text_editor::Content::with_text(&done.script));
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                Task::none()
            }
            Message::Save => {
                notice = self.save(library, false);
                Task::none()
            }
            Message::KeepAsIs => {
                notice = self.save(library, true);
                Task::none()
            }
        };
        (task, notice)
    }

    /// The selected object's data, if there is one.
    fn current(&self) -> Option<(&Data, &Behind)> {
        let data = self.data.as_deref()?;
        Some((data, data.behind.get(self.selected)?))
    }

    /// Reads the selected mod's copy and starts the editor from the patch's
    /// merge, or from the game's current version.
    fn prepare(&mut self, library: &Library) {
        self.mod_text = None;
        self.editor = None;
        self.notes.clear();
        self.warnings.clear();
        self.error = None;
        self.show_game_changes = false;
        let (mod_text, initial) = {
            let Some((data, b)) = self.current() else { return };
            let initial = library
                .patch
                .as_ref()
                .and_then(|p| p.get(&b.category, &b.key))
                .map(|m| m.script.clone())
                .or_else(|| b.now.as_ref().map(|n| n.text.clone()))
                .unwrap_or_else(|| b.was.text.clone());
            (read_mod_copy(data, b), initial)
        };
        self.mod_text = mod_text;
        self.editor = Some(text_editor::Content::with_text(&initial));
    }

    fn update_ai(&mut self, library: &Library) -> Task<Message> {
        if self.busy {
            return Task::none();
        }
        let Some((data, b)) = self.current() else { return Task::none() };
        let Some(now) = b.now.clone() else {
            self.error = Some(t!("This object was removed from Stellaris in this update."));
            return Task::none();
        };
        let Some(mod_text) = self.mod_text.clone() else {
            self.error = Some(t!("The mod's copy couldn't be read, so it can't be updated here."));
            return Task::none();
        };
        let Some((old_version, new_version)) = data.versions.clone() else { return Task::none() };
        let index = self.selected;
        let mod_name = data.names.get(b.mod_position).cloned().unwrap_or_default();
        let existing = library.patch.as_ref().and_then(|p| p.get(&b.category, &b.key)).map(|m| m.script.clone());
        let settings = library.settings.clone();
        let category = b.category.clone();
        let key = b.key.clone();
        let file = b.file.clone();
        let was = b.was.clone();
        self.busy = true;
        self.error = None;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let settings = settings.with_keyring().settings;
                    let provider = settings.ready_provider().ok_or_else(|| t!("Set up an AI provider in the settings first"))?;
                    ai::set_instructions(&settings.ai_instructions);
                    let source = |label: &str, file: &str, text: &str| Source { label: label.to_owned(), file: file.to_owned(), text: text.to_owned() };
                    let before = source(&tf!("Stellaris {version}", version = old_version.as_str()), &was.file, &was.text);
                    let after = source(&tf!("Stellaris {version}", version = new_version.as_str()), &now.file, &now.text);
                    let copy_text = existing.as_deref().unwrap_or(&mod_text);
                    let mod_copy = source(&mod_name, &file, copy_text);
                    let mod_own = source(&mod_name, &file, &mod_text);
                    let versions = Versions { before: &before, after: &after, mod_copy: &mod_copy };
                    let check = |text: &str| merge_dialog::validate(&category, &key, text);
                    let checked = ai::update_checked(&provider, &category, &key, &versions, &check, &mut |_| {})?;
                    let script = match &checked.script {
                        Ok(script) => script.clone(),
                        Err(_) => checked.merged.script.clone(),
                    };
                    let known = [was.text.as_str(), now.text.as_str(), mod_copy.text.as_str(), mod_own.text.as_str()];
                    let warnings = vocabulary::unknown(&script, known);
                    Ok(AiDone { script, notes: checked.merged.notes, warnings })
                })
                .await
                .unwrap_or_else(|_| Err(t!("The update failed")))
            },
            move |result| Message::AiDone(index, result),
        )
    }

    /// Saves the editor's text, or with `keep` the mod's untouched copy, to
    /// the merged patch.
    fn save(&mut self, library: &mut Library, keep: bool) -> Notice {
        let (data, b) = self.current()?;
        let category = b.category.clone();
        let key = b.key.clone();
        let file = b.file.clone();
        let position = b.mod_position;
        let Some(now) = b.now.clone() else {
            return Some((t!("This object was removed from Stellaris in this update."), true));
        };
        let Some(mod_text) = self.mod_text.clone() else {
            return Some((t!("The mod's copy couldn't be read, so it can't be updated here."), true));
        };
        let text = if keep {
            mod_text.clone()
        } else {
            let editor = self.editor.as_ref()?;
            editor.text()
        };
        let script = match merge_dialog::validate(&category, &key, &text) {
            Ok(script) => script,
            Err(e) => return Some((e, true)),
        };
        let name = data.names.get(position).cloned().unwrap_or_default();
        let id = data.ids.get(position).cloned().unwrap_or_default();
        let existing = library.patch.as_ref().and_then(|p| p.get(&category, &key)).cloned();
        let prints = update_prints(existing.as_ref(), &now, &id, &name, &file, &mod_text);
        match library.save_merge(&category, &key, &script, prints) {
            Ok(message) => {
                self.error = None;
                Some((message, false))
            }
            Err(e) => Some((e, true)),
        }
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let Some(data) = &self.data else {
            return placeholder(p, if self.loading { t!("Comparing the game with your mods…") } else { t!("Changed by the Game Update") }, t!("Scan the load order to find objects your mods replace that a game update changed."));
        };
        if data.behind.is_empty() {
            let about = match &data.versions {
                Some((old, new)) => tf!("Nothing to do: between Stellaris {old} and {new}, the update left every object your mods replace alone.", old = old.as_str(), new = new.as_str()),
                None => t!("The app saves a copy of the game's objects at each scan. Once Stellaris updates, the objects the update changed that your mods replace will be listed here."),
            };
            return placeholder(p, t!("No objects left behind by the update"), about);
        }
        row![self.list(library, p, data), self.detail(library, p, data)].spacing(12).height(Fill).into()
    }

    fn list<'a>(&'a self, library: &'a Library, p: &'a Palette, data: &'a Data) -> Element<'a, Message> {
        let rows = column(data.behind.iter().enumerate().map(|(i, b)| {
            let selected = i == self.selected;
            let mod_name = data.names.get(b.mod_position).cloned().unwrap_or_default();
            let saved = library.merged(&b.category, &b.key);            let status: Element<'a, Message> = match (&b.now, saved) {
                (None, _) => chip(t!("Removed"), p.warning),
                (Some(_), true) => chip(t!("In patch"), p.success),
                (Some(_), false) => chip(t!("Open"), p.accent),
            };
            let subtitle = match &b.now {
                Some(_) => format!("{} · {mod_name}", b.category),
                None => tf!("Removed from the game · {mod_name}", mod_name = mod_name.as_str()),
            };
            button(
                row![
                    container(space()).width(4).height(40).style(move |_| surface(if selected { p.accent } else { p.outline }, p.accent, 2.0)),
                    column![text(b.key.as_str()).font(MONO).size(13).wrapping(text::Wrapping::Glyph), text(subtitle).size(11).color(c(p.muted)).wrapping(text::Wrapping::Glyph)].spacing(4).width(Fill),
                    status,
                ]
                .spacing(10)
                .align_y(iced::Center),
            )
            .width(Fill)
            .padding([8, 10])
            .on_press(Message::Select(i))
            .style(move |_, s| {
                let mut st = if selected { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) };
                st.border.radius = 14.0.into();
                st
            })
            .into()
        }))
        .spacing(4);
        let versions = data.versions.as_ref().map_or_else(String::new, |(old, new)| tf!("Stellaris {old} → {new}", old = old.as_str(), new = new.as_str()));
        container(
            column![
                row![text(tnf!("{count} object", "{count} objects", count = data.behind.len())).size(20), space().width(Fill), text(versions).font(MONO).size(11).color(c(p.muted))].align_y(iced::Center),
                text(t!("These mods still load their own copy of an object the base game changed.")).size(12).color(c(p.muted)),
                scrollable(rows).height(Fill),
            ]
            .spacing(10),
        )
        .width(360)
        .height(Fill)
        .padding(14)
        .style(move |_| surface(p.container_low, p.on_window, 24.0))
        .into()
    }

    fn detail<'a>(&'a self, library: &'a Library, p: &'a Palette, data: &'a Data) -> Element<'a, Message> {
        let Some(b) = data.behind.get(self.selected) else { return placeholder(p, String::new(), String::new()) };
        let mod_name = data.names.get(b.mod_position).cloned().unwrap_or_default();
        let (old_version, new_version) = match &data.versions {
            Some((old, new)) => (old.clone(), new.clone()),
            None => (String::new(), String::new()),
        };
        let saved = library.merged(&b.category, &b.key);
        let head = row![
            column![text(b.category.as_str()).size(12).color(c(p.accent)), text(b.key.as_str()).font(MONO).size(24)].spacing(2).width(Fill),
            chip(mod_name.clone(), p.accent),
            icon(icons::NEXT, 14, p.muted),
            chip(tf!("Stellaris {version}", version = new_version.as_str()), p.success),
            if saved { filled_chip(t!("Updated in the patch"), p.accent, p.on_accent) } else { space().into() },
        ]
        .spacing(8)
        .align_y(iced::Center)
        .padding([0, 8]);
        let about = match (&b.now, &self.mod_text) {
            (None, _) => note(p, t!("This object was removed from Stellaris in this update."), p.warning),
            (Some(_), None) => note(p, t!("The mod's copy couldn't be read, so it can't be updated here."), p.warning),
            (Some(_), Some(_)) => note(p, tf!("{mod_name} still uses its own copy, from {file}.", mod_name = mod_name.as_str(), file = b.file.as_str()), p.accent),
        };
        let mut notes = column![about].spacing(6);
        if !self.notes.trim().is_empty() {
            notes = notes.push(note(p, tf!("Notes from the model: {notes}", notes = self.notes.trim()), p.success));
        }
        if !self.warnings.is_empty() {
            notes = notes.push(note(p, tf!("Not found in Stellaris {version} or the mod's copy: {keys}. Check these before saving.", version = new_version.as_str(), keys = self.warnings.join(", ")), p.warning));
        }
        if let Some(error) = &self.error {
            notes = notes.push(note(p, error.clone(), p.error));
        }
        if data.unreadable > 0 {
            notes = notes.push(note(p, tnf!("{count} object was skipped because a mod's file couldn't be read", "{count} objects were skipped because a mod's file couldn't be read", count = data.unreadable), p.warning));
        }
        let body = match (&b.now, &self.mod_text) {
            (None, _) => row![code_pane(p, tf!("Stellaris {version}", version = old_version.as_str()), b.was.file.clone(), &b.was.text, Fill), code_pane(p, tf!("Stellaris {version}", version = new_version.as_str()), t!("Removed from the game"), "", Fill)].spacing(12).height(Fill),
            (Some(now), Some(_)) if self.show_game_changes => {
                row![code_pane(p, tf!("Stellaris {version}", version = old_version.as_str()), b.was.file.clone(), &b.was.text, Fill), code_pane(p, tf!("Stellaris {version}", version = new_version.as_str()), now.file.clone(), &now.text, Fill)].spacing(12).height(Fill)
            }
            (Some(now), Some(mod_text)) => {
                let left = code_pane(p, mod_name.clone(), b.file.clone(), mod_text, Fill);
                let right = self.editor_pane(p, now, saved);
                row![container(left).width(Length::FillPortion(1)), container(right).width(Length::FillPortion(1))].spacing(12).height(Fill)
            }
            (Some(now), None) => row![code_pane(p, tf!("Stellaris {version}", version = old_version.as_str()), b.was.file.clone(), &b.was.text, Fill), code_pane(p, tf!("Stellaris {version}", version = new_version.as_str()), now.file.clone(), &now.text, Fill)].spacing(12).height(Fill),
        };
        let has_mod = self.mod_text.is_some() && b.now.is_some();
        let actions = row![
            button(row![icon(icons::AI, 18, p.on_accent), text(if self.busy { t!("Updating…") } else { t!("Update with AI") }).size(14).color(c(p.on_accent))].spacing(8).align_y(iced::Center))
                .padding([10, 18])
                .on_press_maybe((has_mod && !self.busy).then_some(Message::UpdateAi))
                .style(move |_, s| pill(p.accent, p.on_accent, s)),
            button(text(t!("Keep as is (the mod's version)")).size(13))
                .padding([10, 16])
                .on_press_maybe(has_mod.then_some(Message::KeepAsIs))
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
            button(text(t!("Save to Merged Patch")).size(13))
                .padding([10, 16])
                .on_press_maybe((has_mod && self.editor.is_some()).then_some(Message::Save))
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
            space().width(Fill),
            button(text(t!("Use Mod's Version")).size(12))
                .padding([8, 12])
                .on_press_maybe(has_mod.then_some(Message::UseModVersion))
                .style(move |_, s| ghost(p.on_window, s)),
            button(text(t!("Use Game's Version")).size(12))
                .padding([8, 12])
                .on_press_maybe(has_mod.then_some(Message::UseGameVersion))
                .style(move |_, s| ghost(p.on_window, s)),
            button(text(if self.show_game_changes { t!("Compare with the mod's copy") } else { t!("Game Changes") }).size(12))
                .padding([8, 12])
                .on_press(Message::ToggleGameChanges)
                .style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        let actions = container(actions).padding(14).width(Fill).style(move |_| surface(p.container_high, p.on_window, 24.0));
        column![head, notes, body, actions].spacing(12).width(Fill).into()
    }

    fn editor_pane<'a>(&'a self, p: &'a Palette, now: &'a Saved, saved: bool) -> Element<'a, Message> {
        let title = if saved { t!("Updated in the merged patch") } else { t!("Updated copy") };
        let Some(editor) = &self.editor else { return placeholder(p, String::new(), String::new()) };
        let area = text_editor(editor)
            .on_action(Message::EditorAction)
            .font(MONO)
            .size(12.5)
            .padding(10)
            .height(Fill)
            .style(move |_, _| text_editor::Style {
                background: iced::Background::Color(c(p.window)),
                border: Border { radius: 12.0.into(), width: 1.0, color: alpha(p.outline, 0.4) },
                placeholder: c(p.muted),
                value: c(p.on_window),
                selection: c(p.secondary),
            });
        column![
            column![text(title).size(14), text(now.file.as_str()).font(MONO).size(11).color(c(p.muted))].spacing(2),
            container(area).width(Fill).height(Fill),
        ]
        .spacing(10)
        .into()
    }
}

/// Reads the game's saved objects and compares them with the ones on disk.
fn build(analysis: &Analysis, game_dir: Option<PathBuf>, version: Option<String>) -> Data {
    let mut data = Data { revision: analysis.revision, names: analysis.names.clone(), ids: analysis.ids.clone(), roots: analysis.roots.clone(), ..Default::default() };
    let (Some(game_dir), Some(version)) = (game_dir, version) else { return data };
    let dir = base_game::dir();
    let current = match base_game::ensure(&dir, &game_dir, &version) {
        Ok(current) => current,
        Err(e) => {
            diagnostics::log!("scan", "Could not save the base game's objects: {e}");
            return data;
        }
    };
    let Some(previous) = base_game::previous(&dir, &version) else { return data };
    let (found, unreadable) = base_game::behind_counting(&previous, &current, &analysis.report.defined, &analysis.roots);
    data.versions = Some((previous.version.clone(), version));
    data.behind = found;
    data.unreadable = unreadable;
    data
}

/// The mod's copy of the object as it is on disk now.
fn read_mod_copy(data: &Data, b: &Behind) -> Option<String> {
    let root = data.roots.get(b.mod_position)?.as_deref()?;
    let bytes = std::fs::read(root.join(&b.file)).ok()?;
    drukhal_core::merge::source::extract(&b.category, &b.key, String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}'))
}

/// Fingerprints of the updated object: the game's new version and the mod's
/// copy, keeping the other mods the patch's merge was made from.
fn update_prints(existing: Option<&Merge>, vanilla: &Saved, id: &str, name: &str, file: &str, text: &str) -> Vec<Print> {
    let mut prints = existing.map(|m| m.prints.clone()).unwrap_or_default();
    prints.retain(|p| p.mod_id != VANILLA && p.mod_id != id);
    prints.insert(0, Print::new(VANILLA, "Vanilla", &vanilla.file, &vanilla.text));
    prints.insert(1, Print::new(id, name, file, text));
    prints
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(text: &str) -> Saved {
        Saved { file: "common/x/a.txt".into(), text: text.into() }
    }

    #[test]
    fn prints_keep_other_mods_and_replace_the_game_and_this_one() {
        let game = saved("new");
        let existing = Merge {
            category: "common/x".into(),
            key: "a".into(),
            script: "script".into(),
            sources: vec!["Other".into(), "Here".into()],
            file: "common/x/zz.txt".into(),
            prints: vec![Print::new(VANILLA, "Vanilla", "common/x/a.txt", "old"), Print::new("mod/other.mod", "Other", "common/x/o.txt", "o"), Print::new("mod/here.mod", "Here", "common/x/h.txt", "h")],
            game_version: None,
            scripts: Vec::new(),
            accepted: None,
        };
        let prints = update_prints(Some(&existing), &game, "mod/here.mod", "Here", "common/x/h.txt", "h2");
        assert_eq!(prints[0].mod_id, VANILLA);
        assert_eq!(prints[0].hash, Print::new(VANILLA, "Vanilla", "common/x/a.txt", "new").hash);
        assert_eq!(prints[1].mod_id, "mod/here.mod");
        assert_eq!(prints[2].mod_id, "mod/other.mod");
        assert_eq!(prints.len(), 3);
    }

    #[test]
    fn prints_without_a_merge_hold_the_game_and_the_mod() {
        let prints = update_prints(None, &saved("new"), "mod/a.mod", "A", "common/x/a.txt", "mod");
        assert_eq!(prints.len(), 2);
        assert_eq!(prints[1].mod_id, "mod/a.mod");
    }
}
