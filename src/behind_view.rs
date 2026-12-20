//! Objects the last game update changed that enabled mods still replace:
//! the mod keeps loading its own copy, so the game's changes to them are
//! silently lost. Each can be brought up to date with AI, kept as it is, and
//! saved to the merged patch; the versions can be compared side by side.
//!
//! The list comes from `merge::base_game`: a snapshot of the game's objects
//! is taken on every scan, so the first scan after an update can compare the
//! new objects with the previous ones. "Update All" sends every request off
//! the UI thread, then shows each result to save or keep before writing it.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use drukhal_core::diff::{self, Diff};
use drukhal_core::merge::ai::{self, CancelToken, Estimate, MergedScript, Price, Provider, Versions};
use drukhal_core::merge::base_game::{self, Behind, Saved, Snapshot};
use drukhal_core::merge::inline_scripts::{self, InlineScriptComparison};
use drukhal_core::merge::patch::{self, Merge, Print, VANILLA};
use drukhal_core::merge::scan::Analysis;
use drukhal_core::merge::snapshot;
use drukhal_core::merge::source::{self, Source};
use drukhal_core::merge::update_all;
use drukhal_core::merge::{validate, vocabulary};
use drukhal_core::{diagnostics, merge_dialog};
use iced::futures::SinkExt;
use iced::widget::{button, column, container, mouse_area, opaque, pin, row, scrollable, space, stack, text, text_editor, text_input, tooltip};
use iced::{Background, Border, Color, Element, Fill, Length, Point, Shadow, Task, Vector, keyboard};

use crate::clausewitz_highlight::{self, ClausewitzHighlighter, ClausewitzSettings};
use crate::code_editor::{self, code_editor};
use crate::conflicts_view::{clamp_top, counterpart, normalized, rebuilt};
use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, alpha, c, chip, filled_chip, ghost, icon, icons, pill, surface};
use crate::tool_ui::{self, AiThinking, code_pane, note, placeholder};

/// Keys in the settings' ignore set that belong to this tool (versioned
/// "Kept as-is" acknowledgments for vanilla objects changed behind mods).
pub const ACK_PREFIX: &str = "behind:";

pub fn ack_key(category: &str, key: &str) -> String {
    format!("{ACK_PREFIX}:{category}:{key}")
}

/// Everything the view needs from a scan, worked out off the UI thread.
#[derive(Debug, Default)]
pub struct Data {
    pub revision: u64,
    pub names: Vec<String>,
    pub ids: Vec<String>,
    pub roots: Vec<Option<PathBuf>>,
    pub behind: Vec<Behind>,
    /// Precomputed `patch::fingerprint` for each `behind[i].now.text`.
    pub now_hashes: Vec<Option<String>>,
    /// The game versions compared: the one the mods were written against,
    /// and the installed one.
    pub versions: Option<(String, String)>,
    /// Objects skipped because the mod's file couldn't be read.
    pub unreadable: usize,
    /// The game's objects before the update, for the inline scripts a mod
    /// replaced and the game has since changed.
    pub previous: Option<Arc<Snapshot>>,
}

fn is_acknowledged(library: &Library, data: &Data, idx: usize) -> bool {
    let Some(b) = data.behind.get(idx) else { return false };
    let key = ack_key(&b.category, &b.key);
    if !library.settings.ignored.contains(&key) {
        return false;
    }
    if let Some(prints) = library.settings.ignored_prints.get(&key) {
        let computed_now;
        let now_hash = match data.now_hashes.get(idx).and_then(Option::as_deref) {
            Some(h) => Some(h),
            None => {
                computed_now = b.now.as_ref().map(|s| patch::fingerprint(&s.text));
                computed_now.as_deref()
            }
        };
        if let Some(now_hash) = now_hash
            && !prints.iter().any(|p| p.mod_id == VANILLA && p.hash == now_hash)
        {
            return false;
        }
        if let Some(mod_id) = data.ids.get(b.mod_position)
            && !mod_id.is_empty()
            && !prints.iter().any(|p| p.mod_id == *mod_id)
        {
            return false;
        }
    }
    true
}

fn is_addressed(library: &Library, data: &Data, idx: usize) -> bool {
    data.behind
        .get(idx)
        .is_some_and(|b| library.merged(&b.category, &b.key) || is_acknowledged(library, data, idx))
}

/// What one AI update produced, ready to review and save.
#[derive(Debug, Clone)]
pub struct AiDone {
    script: String,
    notes: String,
    warnings: Vec<String>,
    /// Inline scripts the model brought forward alongside the object.
    scripts: Vec<MergedScript>,
    /// The last answer failed the checks even after a correction; the
    /// unchecked text is kept so it can be fixed by hand.
    problem: Option<String>,
}

/// One replaced inline script, with the three versions the AI needs.
#[derive(Debug)]
struct ScriptUpdate {
    name: String,
    path: String,
    before: Source,
    after: Source,
    mod_copy: Source,
    prints: Vec<Print>,
}

/// The editable right-hand side of the inline script sheet.
struct InlineEdit {
    editor: code_editor::Content,
    /// The script name to save under; saving writes
    /// `common/inline_scripts/<name>.txt` in the patch.
    name: String,
    /// The last result of a merge or a save, and whether it failed.
    banner: Option<(String, bool)>,
    /// Set while an AI merge of the shown script runs.
    running: Option<ai::CancelToken>,
}

/// The name an inline script comparison is saved under by default: the
/// version's own, unless the left side is the base game's.
fn inline_default_name(c: &InlineScriptComparison) -> String {
    if c.left.source_label.eq_ignore_ascii_case("Vanilla") {
        c.right.name.clone()
    } else {
        c.left.name.clone()
    }
}

fn inline_print(file: &inline_scripts::InlineScriptFile) -> Print {
    let id = if file.source_label.eq_ignore_ascii_case("Vanilla") {
        VANILLA
    } else {
        &file.source_label
    };
    Print::new(id, &file.source_label, &file.path, &file.text)
}

/// One object's update, with everything the request needs owned so it can
/// run on a worker thread.
#[derive(Clone)]
struct Job {
    category: String,
    key: String,
    before: Source,
    after: Source,
    /// What the AI brings forward: the patch's merge if it has one, else the
    /// mod's copy.
    mod_copy: Source,
    /// The mod's own copy, for its replaced inline scripts.
    mod_text: Source,
    game_dir: Option<PathBuf>,
    mod_root: Option<PathBuf>,
    mod_id: String,
    previous: Option<Arc<Snapshot>>,
    version: String,
}

impl Job {
    fn new(data: &Data, b: &Behind, now: &Saved, mod_text: &str, existing: Option<&str>, game_dir: Option<PathBuf>) -> Self {
        let label = data.names.get(b.mod_position).cloned().unwrap_or_default();
        let copy = |text: &str| Source {
            label: label.clone(),
            file: b.file.clone(),
            text: text.to_owned(),
        };
        let (old, new) = data.versions.clone().unwrap_or_default();
        Self {
            category: b.category.clone(),
            key: b.key.clone(),
            before: Source {
                label: tf!("Stellaris {version}", version = old.as_str()),
                file: b.was.file.clone(),
                text: b.was.text.clone(),
            },
            after: Source {
                label: tf!("Stellaris {version}", version = new.as_str()),
                file: now.file.clone(),
                text: now.text.clone(),
            },
            mod_copy: copy(existing.unwrap_or(mod_text)),
            mod_text: copy(mod_text),
            game_dir,
            mod_root: data.roots.get(b.mod_position).cloned().flatten(),
            mod_id: data.ids.get(b.mod_position).cloned().unwrap_or_default(),
            previous: data.previous.clone(),
            version: new,
        }
    }

    fn versions(&self) -> Versions<'_> {
        Versions {
            before: &self.before,
            after: &self.after,
            mod_copy: &self.mod_copy,
        }
    }

    /// The mod's replacements of vanilla inline scripts that the game
    /// changed, as three versions to merge (all read with `inline_scripts`).
    fn script_updates(&self) -> Vec<ScriptUpdate> {
        let (Some(game_dir), Some(previous)) = (self.game_dir.as_deref(), self.previous.as_deref()) else {
            return Vec::new();
        };
        let game_roots = [("Vanilla", game_dir)];
        let mod_roots: Vec<(&str, &Path)> = self
            .mod_root
            .as_deref()
            .map(|root| vec![(self.mod_copy.label.as_str(), root)])
            .unwrap_or_default();
        let mut found = Vec::new();
        for (old_name, mod_name) in inline_scripts::replaced_call_pairs(&self.before.text, &self.mod_text.text) {
            let Some(old) = previous.script(&old_name) else { continue };
            let Some(new) = inline_scripts::read_inline_script(&game_roots, &old_name) else {
                continue;
            };
            if old.text.trim() == new.text.trim() {
                continue;
            }
            let Some(mod_file) = inline_scripts::read_inline_script(&mod_roots, &mod_name) else {
                continue;
            };
            let Some(path) = inline_scripts::file_path(&mod_name) else { continue };
            found.push(ScriptUpdate {
                name: mod_name,
                path,
                before: Source {
                    label: previous.version.clone(),
                    file: old.file.clone(),
                    text: old.text.clone(),
                },
                after: Source {
                    label: self.version.clone(),
                    file: new.path.clone(),
                    text: new.text.clone(),
                },
                mod_copy: Source {
                    label: self.mod_copy.label.clone(),
                    file: mod_file.path.clone(),
                    text: mod_file.text.clone(),
                },
                prints: vec![
                    Print::new(VANILLA, "Vanilla", &new.path, &new.text),
                    Print::new(&self.mod_id, &self.mod_copy.label, &mod_file.path, &mod_file.text),
                ],
            });
        }
        found
    }

    /// Brings each changed companion script forward. Saved with the object
    /// so the merged object still calls a script that works.
    fn companion_scripts(&self, provider: &Provider, cancel: Option<&CancelToken>, on: &mut dyn FnMut(ai::Progress)) -> Result<Vec<MergedScript>, String> {
        let mut updated = Vec::new();
        for script in self.script_updates() {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(t!("Stopped"));
            }
            let check = |text: &str| {
                let value = validate::validate_file(&script.path, text, Some(&script.before), std::slice::from_ref(&script.mod_copy), None);
                match value.error_summary() {
                    Some(problems) => Err(problems),
                    None => Ok(value.normalized),
                }
            };
            let versions = Versions {
                before: &script.before,
                after: &script.after,
                mod_copy: &script.mod_copy,
            };
            let checked = ai::update_file_checked(provider, "common/inline_scripts", &script.name, &versions, &check, on)?;
            let text = checked.script.map_err(|problem| {
                tf!(
                    "The replaced inline script `{name}` was rejected: {problem}",
                    name = script.name.as_str(),
                    problem = problem.as_str()
                )
            })?;
            updated.push(MergedScript {
                name: script.name,
                script: text,
                prints: script.prints,
            });
        }
        Ok(updated)
    }

    fn run(&self, provider: &Provider, cancel: Option<&CancelToken>, on: &mut dyn FnMut(ai::Progress)) -> Result<AiDone, String> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(t!("Stopped"));
        }
        let check = |text: &str| merge_dialog::validate(&self.category, &self.key, text);
        let checked = ai::update_checked_cancellable(provider, &self.category, &self.key, &self.versions(), &check, cancel, on)?;
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(t!("Stopped"));
        }
        let scripts = self.companion_scripts(provider, cancel, on)?;
        let problem = checked.script.as_ref().err().cloned();
        let script = match &checked.script {
            Ok(script) => script.clone(),
            Err(_) => checked.merged.script.clone(),
        };
        let known: Vec<&str> = self
            .previous
            .iter()
            .flat_map(|snapshot| snapshot.texts())
            .chain([
                self.before.text.as_str(),
                self.after.text.as_str(),
                self.mod_copy.text.as_str(),
                self.mod_text.text.as_str(),
            ])
            .collect();
        let warnings = vocabulary::unknown(&script, known);
        Ok(AiDone {
            script,
            notes: checked.merged.notes,
            warnings,
            scripts,
            problem,
        })
    }
}

/// A batch's inputs, built once off the UI thread.
pub struct BatchPlan {
    jobs: Vec<Job>,
    /// Index into the displayed list, parallel to `jobs`.
    indices: Vec<usize>,
    mod_texts: Vec<String>,
    estimate: Estimate,
    model: String,
    parallel: usize,
    /// Objects whose mod copy couldn't be read.
    unreadable: Vec<(usize, String)>,
    provider: Provider,
}

impl std::fmt::Debug for BatchPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BatchPlan")
            .field("objects", &self.jobs.len())
            .field("parallel", &self.parallel)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Confirm,
    Running,
    Review,
    Summary,
}

struct Batch {
    id: u64,
    plan: Arc<BatchPlan>,
    phase: Phase,
    cancel: CancelToken,
    results: Vec<(usize, Result<AiDone, String>)>,
    ready: Vec<(usize, AiDone)>,
    failed: Vec<(usize, String)>,
    not_started: Vec<usize>,
    done: usize,
    at: usize,
    saved: usize,
    skipped: usize,
    price: Option<Price>,
    stopping: bool,
    problem: Option<String>,
    /// Whether the patch was backed up for this run, before its first save.
    backed_up: bool,
}

pub struct State {
    data: Option<Arc<Data>>,
    loading: bool,
    selected: usize,
    /// The mod's copy of the selected object, as it is on disk now.
    mod_text: Option<String>,
    /// The editable updated copy.
    editor: Option<code_editor::Content>,
    /// What the editor started from, for Revert.
    initial: String,
    /// Read-only panes: the mod's copy, then the game's old and new versions.
    mod_pane: Option<code_editor::Content>,
    was_pane: Option<code_editor::Content>,
    now_pane: Option<code_editor::Content>,
    /// The editor against the mod's copy, and the game's old against its new
    /// version; recomputed when either side changes.
    diff: Diff,
    game_diff: Diff,
    /// The selected difference of `diff`.
    change: Option<usize>,
    tool_running: bool,
    /// Inline scripts that differ between the mod's copy and the game's.
    inline: Vec<InlineScriptComparison>,
    inline_open: Option<usize>,
    /// What the sheet is editing: the shown script's version, the name to
    /// save it under, and any AI merge running on it.
    inline_edit: Option<InlineEdit>,
    /// Bumped whenever the sheet's script changes, so an AI answer for a
    /// script no longer shown is dropped.
    inline_run: u64,
    notes: String,
    warnings: Vec<String>,
    error: Option<String>,
    busy: bool,
    ai_run: u64,
    ai_thinking: AiThinking,
    /// Inline scripts brought forward with the selected object's update.
    scripts: Vec<MergedScript>,
    /// The single-object AI update, stopped by its Stop button.
    cancel: Option<CancelToken>,
    stopping: bool,
    /// Why the model's answer failed validation, if it did.
    problem: Option<String>,
    /// The player explicitly accepted that answer.
    confirmed: bool,
    /// Compare the base game's own versions instead of the mod's copy with
    /// the updated one.
    show_game_changes: bool,
    preparing: bool,
    batch: Option<Batch>,
    batch_id: u64,
    /// The text menu of a pane, with where it was opened.
    menu: Option<(Pane, Point)>,
}

/// One of the text panes of the comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    /// The mod's copy.
    Mod,
    /// The editable updated copy.
    Editor,
    /// The game's old version.
    Was,
    /// The game's new version.
    Now,
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Arc<Data>),
    Select(usize),
    /// The next (or previous) object in the list.
    Step(isize),
    /// Opens a pane's Copy, Cut, Paste menu.
    OpenMenu(Pane),
    CloseMenu,
    MenuCopy(Pane),
    MenuCut,
    MenuPaste,
    MenuPasted(Option<String>),
    MenuSelectAll(Pane),
    /// Repairs misplaced braces in the editor.
    MenuLint,
    UpdateAi,
    AiStream(usize, u64, ai::Progress),
    AiDone(usize, u64, Result<AiDone, String>),
    StopAi,
    ToggleThinking,
    ThinkingScrolled(bool),
    /// Save a result validation rejected, after the player asks for it.
    UseAnyway,
    UseModVersion,
    UseGameVersion,
    EditorAction(text_editor::Action),
    ModPaneAction(text_editor::Action),
    /// An action on the game's old (0) or new (1) version.
    GamePaneAction(usize, text_editor::Action),
    /// Back to the text the editor started from.
    Revert,
    StepChange(isize),
    /// Copies the selected difference from the mod's copy into the editor.
    TakeChange,
    InlineHunkAction(usize),
    MergeTool,
    MergeToolDone(usize, String, Result<Option<String>, String>),
    CopyReport,
    OpenInline,
    SelectInline(usize),
    CloseInline,
    /// The name to save the shown inline script under.
    InlineName(String),
    InlineAction(text_editor::Action),
    InlineMerge,
    InlineStop,
    /// The AI's answer for the inline script of that run.
    InlineMerged(u64, Result<String, String>),
    InlineSave,
    Save,
    /// Save the mod's copy unchanged as the resolution.
    KeepAsIs,
    ToggleGameChanges,
    /// Opens the estimate sheet for every object left behind.
    UpdateAll,
    BatchPrepared(u64, Arc<BatchPlan>),
    BatchFailed(u64, String),
    BatchPrice(u64, Option<Price>),
    BatchConfirm(u64),
    BatchStop(u64),
    BatchClose(u64),
    BatchOne(u64, usize, Result<AiDone, String>),
    BatchFinished(u64, usize),
    BatchSave(u64),
    BatchSkip(u64),
}

pub type Notice = Option<(String, bool)>;

/// What a key press does on this page whatever has focus: the Alt chords of
/// the GTK app's update view, which can't be typed into a text field by
/// mistake, plus Ctrl+S and Ctrl+Shift+F. `Alt+C` copies the highlighted
/// difference over, as it does there.
pub fn chord(key: keyboard::Key<&str>, modifiers: keyboard::Modifiers) -> Option<Message> {
    use keyboard::key::Named;
    let letter = match &key {
        keyboard::Key::Character(c) => Some(c.to_lowercase()),
        _ => None,
    };
    let letter = letter.as_deref();
    if modifiers.command() && !modifiers.alt() {
        return match letter? {
            "s" => Some(Message::Save),
            "f" if modifiers.shift() => Some(Message::MenuLint),
            _ => None,
        };
    }
    if !modifiers.alt() || modifiers.command() || modifiers.shift() || modifiers.logo() {
        return None;
    }
    match (key, letter) {
        (keyboard::Key::Named(Named::PageDown), _) => Some(Message::Step(1)),
        (keyboard::Key::Named(Named::PageUp), _) => Some(Message::Step(-1)),
        (keyboard::Key::Named(Named::ArrowDown), _) | (_, Some("]")) => Some(Message::StepChange(1)),
        (keyboard::Key::Named(Named::ArrowUp), _) | (_, Some("[")) => Some(Message::StepChange(-1)),
        (_, Some("t" | "c")) => Some(Message::TakeChange),
        (_, Some("m")) => Some(Message::UpdateAi),
        (_, Some("e")) => Some(Message::MergeTool),
        (_, Some("s")) => Some(Message::Save),
        _ => None,
    }
}

/// Messages sent by the batch's workers to the UI's stream.
enum BatchEvent {
    One(usize, Result<AiDone, String>),
    WorkerDone,
}

impl State {
    pub fn new() -> Self {
        Self {
            data: None,
            loading: false,
            selected: 0,
            mod_text: None,
            editor: None,
            initial: String::new(),
            mod_pane: None,
            was_pane: None,
            now_pane: None,
            diff: Diff::default(),
            game_diff: Diff::default(),
            change: None,
            tool_running: false,
            inline: Vec::new(),
            inline_open: None,
            inline_edit: None,
            inline_run: 0,
            notes: String::new(),
            warnings: Vec::new(),
            error: None,
            busy: false,
            ai_run: 0,
            ai_thinking: AiThinking::default(),
            scripts: Vec::new(),
            cancel: None,
            stopping: false,
            problem: None,
            confirmed: false,
            show_game_changes: false,
            preparing: false,
            batch: None,
            batch_id: 0,
            menu: None,
        }
    }

    /// Forgets what was scanned; the next time the tool is opened it reads
    /// the game and the mods again.
    pub fn reset(&mut self) {
        if let Some(batch) = self.batch.take() {
            batch.cancel.cancel();
        }
        self.data = None;
        self.loading = false;
        self.selected = 0;
        self.mod_text = None;
        self.clear_panes();
        self.tool_running = false;
        self.notes.clear();
        self.warnings.clear();
        self.error = None;
        self.busy = false;
        self.ai_run = self.ai_run.wrapping_add(1);
        self.ai_thinking.clear();
        self.scripts.clear();
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.stopping = false;
        self.problem = None;
        self.confirmed = false;
        self.show_game_changes = false;
        self.preparing = false;
        self.batch = None;
        self.batch_id += 1;
        self.menu = None;
    }

    /// Whether a sheet of this tool is over the page.
    pub fn has_sheet(&self) -> bool {
        self.batch.is_some() || self.inline_open.is_some()
    }

    /// Closes a sheet or menu left open over the page, stopping a run in
    /// progress.
    pub fn close_sheet(&mut self) {
        if let Some(batch) = &self.batch {
            batch.cancel.cancel();
        }
        self.batch = None;
        self.inline_open = None;
        self.menu = None;
    }

    /// Puts an opened menu where the pointer is.
    pub fn place_menu(&mut self, at: Point) {
        if let Some((_, place)) = &mut self.menu {
            *place = at;
        }
    }

    /// Summary of any game update comparison: `(version pair, count of unaddressed vanilla objects changed behind mods)`.
    pub fn summary(&self, library: &Library) -> Option<(Option<(String, String)>, usize)> {
        self.data.as_ref().map(|d| {
            let open = d
                .behind
                .iter()
                .enumerate()
                .filter(|(i, b)| b.now.is_some() && !is_addressed(library, d, *i))
                .count();
            (d.versions.clone(), open)
        })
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
        if matches!(
            message,
            Message::Select(_)
                | Message::Step(_)
                | Message::StepChange(_)
                | Message::TakeChange
                | Message::InlineHunkAction(_)
                | Message::UpdateAi
                | Message::MergeTool
                | Message::Save
                | Message::KeepAsIs
                | Message::MenuLint
        ) {
            self.menu = None;
        }
        // The result of a run is for the object it started on, so the list
        // stays put while one is running.
        if self.busy && matches!(message, Message::Select(_) | Message::Step(_)) {
            return (Task::none(), None);
        }
        // The hidden editor isn't the comparison on show.
        if self.show_game_changes
            && matches!(
                message,
                Message::MenuLint | Message::Save | Message::UpdateAi | Message::MergeTool | Message::InlineHunkAction(_)
            )
        {
            return (Task::none(), None);
        }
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
            Message::Step(by) => {
                let count = self.data.as_ref().map_or(0, |d| d.behind.len());
                let to = (self.selected as isize + by).clamp(0, count.saturating_sub(1) as isize) as usize;
                if count == 0 || to == self.selected {
                    return (Task::none(), None);
                }
                self.selected = to;
                self.prepare(library);
                let last = count.saturating_sub(1).max(1) as f32;
                iced::widget::operation::snap_to(
                    list_id(),
                    iced::widget::operation::RelativeOffset {
                        x: None,
                        y: Some(to as f32 / last),
                    },
                )
            }
            Message::OpenMenu(pane) => {
                self.menu = Some((pane, Point::ORIGIN));
                Task::none()
            }
            Message::CloseMenu => {
                self.menu = None;
                Task::none()
            }
            Message::MenuCopy(pane) => {
                self.menu = None;
                match self.content(pane).and_then(code_editor::Content::selection) {
                    Some(selection) => iced::clipboard::write(selection),
                    None => Task::none(),
                }
            }
            Message::MenuCut => {
                self.menu = None;
                match self.editor.as_ref().and_then(code_editor::Content::selection) {
                    Some(selection) if !self.busy => {
                        self.act_on(Pane::Editor, text_editor::Action::Edit(text_editor::Edit::Delete));
                        iced::clipboard::write(selection)
                    }
                    _ => Task::none(),
                }
            }
            Message::MenuPaste => {
                self.menu = None;
                iced::clipboard::read().map(Message::MenuPasted)
            }
            Message::MenuPasted(text) => {
                if let Some(text) = text.filter(|_| !self.busy) {
                    self.act_on(Pane::Editor, text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(text))));
                }
                Task::none()
            }
            Message::MenuSelectAll(pane) => {
                self.menu = None;
                if let Some(content) = self.content_mut(pane) {
                    content.perform(text_editor::Action::SelectAll);
                }
                Task::none()
            }
            Message::MenuLint => {
                self.menu = None;
                notice = self.lint_editor();
                Task::none()
            }
            Message::ToggleGameChanges => {
                self.show_game_changes = !self.show_game_changes;
                Task::none()
            }
            Message::UseModVersion => {
                if let Some(text) = self.mod_text.clone() {
                    self.set_editor(&text);
                    self.clear_ai();
                }
                Task::none()
            }
            Message::UseGameVersion => {
                if let Some(text) = self.current().and_then(|(_, b)| b.now.as_ref()).map(|now| now.text.clone()) {
                    self.set_editor(&text);
                    self.clear_ai();
                }
                Task::none()
            }
            Message::Revert => {
                if self.editor.is_some() {
                    let text = self.initial.clone();
                    self.set_editor(&text);
                    self.clear_ai();
                }
                Task::none()
            }
            Message::EditorAction(action) => {
                let edits = action.is_edit();
                if edits && self.busy {
                    return (Task::none(), None);
                }
                self.act_on(Pane::Editor, action);
                Task::none()
            }
            Message::ModPaneAction(action) => {
                if !action.is_edit() {
                    self.act_on(Pane::Mod, action);
                }
                Task::none()
            }
            Message::GamePaneAction(side, action) => {
                if !action.is_edit() {
                    self.act_on(if side == 0 { Pane::Was } else { Pane::Now }, action);
                }
                Task::none()
            }
            Message::StepChange(by) => {
                if self.show_game_changes {
                    return (Task::none(), None);
                }
                self.change = step_change(self.change, self.diff.hunks.len(), by);
                let line = self
                    .change
                    .and_then(|c| self.diff.hunks.get(c))
                    .map(|hunk| hunk.left.start.saturating_sub(HUNK_CONTEXT));
                if let (Some(line), Some(editor)) = (line, &mut self.editor) {
                    editor.scroll_to_line(line);
                    self.scroll_along(Pane::Editor);
                }
                Task::none()
            }
            Message::TakeChange => {
                if self.busy || self.show_game_changes {
                    return (Task::none(), None);
                }
                if let (Some(hunk), Some(editor), Some(mod_text)) = (self.change, &self.editor, &self.mod_text)
                    && let Some(taken) = take_change(&editor.text(), mod_text, hunk)
                {
                    self.set_editor(&taken);
                    self.change = (!self.diff.hunks.is_empty()).then(|| hunk.min(self.diff.hunks.len() - 1));
                    self.scroll_along(Pane::Editor);
                }
                Task::none()
            }
            Message::InlineHunkAction(line) => {
                if self.busy || self.show_game_changes {
                    return (Task::none(), None);
                }
                if let (Some(hunk), Some(editor), Some(mod_text)) = (self.diff.hunks.iter().position(|h| h.right.contains(&line)), &self.editor, &self.mod_text)
                    && let Some(taken) = take_change(&editor.text(), mod_text, hunk)
                {
                    self.set_editor(&taken);
                    self.change = (!self.diff.hunks.is_empty()).then(|| hunk.min(self.diff.hunks.len() - 1));
                    self.scroll_along(Pane::Editor);
                }
                Task::none()
            }
            Message::MergeTool => {
                let (task, found) = self.merge_tool(library);
                notice = found;
                task
            }
            Message::MergeToolDone(index, tool, result) => {
                self.tool_running = false;
                if index == self.selected {
                    match result {
                        Ok(Some(merged)) => {
                            self.set_editor(&merged);
                            notice = Some((t!("The merge tool's result is in the editor; review and save when ready"), false));
                        }
                        Ok(None) => notice = Some((tf!("{tool} was closed without saving, so nothing changed", tool = tool.as_str()), false)),
                        Err(e) => notice = Some((e, true)),
                    }
                }
                Task::none()
            }
            Message::CopyReport => match self.report() {
                Some(report) => {
                    notice = Some((t!("Copied report for mod author to clipboard"), false));
                    iced::clipboard::write(report)
                }
                None => Task::none(),
            },
            Message::OpenInline => {
                self.show_inline(0);
                Task::none()
            }
            Message::SelectInline(i) => {
                self.show_inline(i);
                Task::none()
            }
            Message::CloseInline => {
                self.close_inline();
                Task::none()
            }
            Message::InlineName(name) => {
                if let Some(edit) = &mut self.inline_edit {
                    edit.name = name;
                }
                Task::none()
            }
            Message::InlineAction(action) => {
                if let Some(edit) = &mut self.inline_edit {
                    edit.editor.perform(action);
                }
                Task::none()
            }
            Message::InlineMerge => self.merge_inline(library),
            Message::InlineStop => {
                if self.inline_edit.as_ref().is_some_and(|edit| edit.running.is_some()) {
                    self.stop_inline();
                    if let Some(edit) = &mut self.inline_edit {
                        edit.banner = Some((t!("The merge was stopped"), true));
                    }
                }
                Task::none()
            }
            Message::InlineMerged(run, result) => {
                if run == self.inline_run
                    && let Some(edit) = &mut self.inline_edit
                {
                    edit.running = None;
                    edit.banner = Some(match result {
                        Ok(script) => {
                            edit.editor = code_editor::Content::with_text(&script);
                            (t!("Merged with AI. Edit the result, then save it."), false)
                        }
                        Err(e) => (e, true),
                    });
                }
                Task::none()
            }
            Message::InlineSave => {
                let Some(edit) = &mut self.inline_edit else { return (Task::none(), None) };
                if edit.running.is_some() {
                    return (Task::none(), None);
                }
                let Some(at) = self.inline_open else { return (Task::none(), None) };
                let Some(c) = self.inline.get(at) else { return (Task::none(), None) };
                let name = edit.name.trim().to_owned();
                let prints = vec![inline_print(&c.left), inline_print(&c.right)];
                let saved = drukhal_core::merge::file_merge::validate("common/inline_scripts", &edit.editor.text())
                    .and_then(|()| library.save_inline_script(&name, &edit.editor.text(), prints));
                match saved {
                    Ok(_) => {
                        let message = tf!("Saved {name} to the merged patch", name = name.as_str());
                        edit.banner = Some((message.clone(), false));
                        notice = Some((message, false));
                    }
                    Err(e) => edit.banner = Some((e, true)),
                }
                Task::none()
            }
            Message::UpdateAi => self.update_ai(library),
            Message::AiStream(index, run, progress) => {
                if index == self.selected && run == self.ai_run {
                    self.ai_thinking.push(progress);
                    if self.ai_thinking.expanded && !self.ai_thinking.detached {
                        return (tool_ui::snap_to_end(thinking_id()), None);
                    }
                }
                Task::none()
            }
            Message::AiDone(index, run, result) => {
                if run != self.ai_run {
                    return (Task::none(), None);
                }
                self.busy = false;
                let cancelled = self.cancel.as_ref().is_some_and(CancelToken::is_cancelled);
                self.cancel = None;
                self.stopping = false;
                if index == self.selected {
                    if cancelled {
                        self.error = Some(t!("Update stopped"));
                    } else {
                        match result {
                            Ok(done) => {
                                self.notes = done.notes;
                                self.warnings = done.warnings;
                                self.scripts = done.scripts;
                                self.problem = done.problem;
                                self.confirmed = false;
                                self.error = None;
                                self.set_editor(&done.script);
                            }
                            Err(e) => self.error = Some(e),
                        }
                    }
                }
                Task::none()
            }
            Message::StopAi => {
                if let Some(cancel) = &self.cancel {
                    cancel.cancel();
                    self.stopping = true;
                    notice = Some((t!("Stopping the update…"), false));
                }
                Task::none()
            }
            Message::ToggleThinking => {
                self.ai_thinking.expanded = !self.ai_thinking.expanded;
                if self.ai_thinking.expanded {
                    self.ai_thinking.detached = false;
                    tool_ui::snap_to_end(thinking_id())
                } else {
                    Task::none()
                }
            }
            Message::ThinkingScrolled(at_end) => {
                self.ai_thinking.detached = !at_end;
                Task::none()
            }
            Message::UseAnyway => {
                if self.problem.is_some() {
                    self.confirmed = true;
                }
                Task::none()
            }
            Message::Save => {
                if !self.busy {
                    notice = self.save(library);
                }
                Task::none()
            }
            Message::KeepAsIs => {
                notice = self.keep_as_is(library);
                Task::none()
            }
            Message::UpdateAll => {
                let (task, found) = self.update_all(library);
                notice = found;
                task
            }
            Message::BatchPrepared(id, plan) => {
                self.preparing = false;
                if id != self.batch_id || self.batch.is_some() {
                    return (Task::none(), None);
                }
                let price_provider = plan.provider.clone();
                self.batch = Some(Batch {
                    id,
                    plan,
                    phase: Phase::Confirm,
                    cancel: CancelToken::new(),
                    results: Vec::new(),
                    ready: Vec::new(),
                    failed: Vec::new(),
                    not_started: Vec::new(),
                    done: 0,
                    at: 0,
                    saved: 0,
                    skipped: 0,
                    price: None,
                    stopping: false,
                    problem: None,
                    backed_up: false,
                });
                Task::perform(
                    async move { tokio::task::spawn_blocking(move || ai::price(&price_provider)).await.ok().flatten() },
                    move |price| Message::BatchPrice(id, price),
                )
            }
            Message::BatchFailed(id, error) => {
                if id == self.batch_id {
                    self.preparing = false;
                }
                notice = Some((error, true));
                Task::none()
            }
            Message::BatchPrice(id, price) => {
                if let Some(batch) = self.batch.as_mut().filter(|b| b.id == id && b.phase == Phase::Confirm) {
                    batch.price = price;
                }
                Task::none()
            }
            Message::BatchConfirm(id) => {
                let start = self
                    .batch
                    .as_ref()
                    .filter(|b| b.id == id && b.phase == Phase::Confirm)
                    .map(|b| (b.plan.clone(), b.cancel.clone()));
                match start {
                    Some((plan, cancel)) => {
                        if let Some(batch) = self.batch.as_mut() {
                            batch.phase = Phase::Running;
                        }
                        run_batch(plan, id, cancel)
                    }
                    None => Task::none(),
                }
            }
            Message::BatchStop(id) => {
                if let Some(batch) = self.batch.as_mut().filter(|b| b.id == id && b.phase == Phase::Running) {
                    batch.cancel.cancel();
                    batch.stopping = true;
                }
                Task::none()
            }
            Message::BatchClose(id) => {
                if self.batch.as_ref().is_some_and(|b| b.id == id) {
                    self.close_sheet();
                }
                Task::none()
            }
            Message::BatchOne(id, position, result) => {
                if let Some(batch) = self.batch.as_mut().filter(|b| b.id == id && b.phase == Phase::Running) {
                    batch.results.push((position, result));
                    batch.done += 1;
                }
                Task::none()
            }
            Message::BatchFinished(id, done) => {
                let sorted = self.batch.as_ref().filter(|b| b.id == id && b.phase == Phase::Running).map(|b| {
                    let total = b.plan.jobs.len();
                    update_all::sort(total, b.results.clone())
                });
                if let (Some(batch), Some(sorted)) = (self.batch.as_mut().filter(|b| b.id == id && b.phase == Phase::Running), sorted) {
                    batch.done = batch.done.max(done);
                    let mut failed = sorted.failed;
                    let mut ready = Vec::new();
                    for (position, result) in sorted.ready {
                        match result.problem {
                            Some(problem) => failed.push((position, problem)),
                            None => ready.push((position, result)),
                        }
                    }
                    failed.extend(batch.plan.unreadable.iter().cloned());
                    failed.sort_by_key(|(position, _)| *position);
                    batch.failed = failed;
                    batch.not_started = sorted.not_started;
                    batch.ready = ready;
                    batch.at = 0;
                    batch.phase = if batch.ready.is_empty() { Phase::Summary } else { Phase::Review };
                    if batch.phase == Phase::Summary {
                        notice = Some((batch_summary(batch), false));
                    }
                }
                Task::none()
            }
            Message::BatchSave(id) => {
                let (Some(data), Some(info)) = (
                    self.data.clone(),
                    self.batch.as_ref().filter(|b| b.id == id && b.phase == Phase::Review).and_then(|b| {
                        let (position, done) = b.ready.get(b.at)?;
                        Some((b.plan.indices.get(*position).copied()?, b.plan.mod_texts.get(*position).cloned()?, done.clone()))
                    }),
                ) else {
                    return (Task::none(), None);
                };
                let (index, mod_text, done) = info;
                let Some(b) = data.behind.get(index).cloned() else {
                    return (Task::none(), None);
                };
                let Some(now) = b.now.clone() else { return (Task::none(), None) };
                // Before the run's first save, so a run that saves nothing leaves no backup.
                let backed_up = self.batch.as_ref().is_some_and(|b| b.backed_up);
                if !backed_up && let Err(error) = library.backup_patch(snapshot::BEFORE_UPDATING_ALL) {
                    if let Some(batch) = self.batch.as_mut().filter(|b| b.id == id) {
                        batch.problem = Some(error);
                    }
                    return (Task::none(), None);
                }
                if let Some(batch) = self.batch.as_mut().filter(|b| b.id == id) {
                    batch.backed_up = true;
                }
                match save_update(library, &data, &b, &now, &mod_text, &done.script, &done.scripts) {
                    Ok(_) => {
                        if let Some(batch) = self.batch.as_mut().filter(|b| b.id == id) {
                            batch.saved += 1;
                            batch.problem = None;
                        }
                        notice = self.advance_batch();
                    }
                    Err(error) => {
                        if let Some(batch) = self.batch.as_mut().filter(|b| b.id == id) {
                            batch.problem = Some(error);
                        }
                    }
                }
                Task::none()
            }
            Message::BatchSkip(id) => {
                notice = self.skip_batch(id);
                Task::none()
            }
        };
        (task, notice)
    }

    /// Passes over the result on show without saving it.
    fn skip_batch(&mut self, id: u64) -> Notice {
        let batch = self.batch.as_mut().filter(|b| b.id == id && b.phase == Phase::Review)?;
        batch.skipped += 1;
        batch.problem = None;
        self.advance_batch()
    }

    /// Moves to the next result, ending the batch with a summary notice.
    fn advance_batch(&mut self) -> Notice {
        let batch = self.batch.as_mut()?;
        batch.at += 1;
        if batch.at < batch.ready.len() {
            return None;
        }
        batch.phase = Phase::Summary;
        batch.problem = None;
        Some((batch_summary(batch), false))
    }

    /// The selected object's data, if there is one.
    fn current(&self) -> Option<(&Data, &Behind)> {
        let data = self.data.as_deref()?;
        Some((data, data.behind.get(self.selected)?))
    }

    /// Reads the selected mod's copy and starts the editor from the patch's
    /// merge, or from the game's current version.
    fn prepare(&mut self, library: &Library) {
        self.menu = None;
        self.mod_text = None;
        self.clear_panes();
        self.notes.clear();
        self.warnings.clear();
        self.error = None;
        self.ai_thinking.clear();
        self.scripts.clear();
        self.problem = None;
        self.confirmed = false;
        self.show_game_changes = false;
        let (mod_text, initial, inline, game) = {
            let Some((data, b)) = self.current() else { return };
            let initial = library
                .patch
                .as_ref()
                .and_then(|p| p.get(&b.category, &b.key))
                .map(|m| m.script.clone())
                .or_else(|| b.now.as_ref().map(|n| n.text.clone()))
                .unwrap_or_else(|| b.was.text.clone());
            let mod_text = read_mod_copy(data, b);
            let inline = match (&mod_text, &b.now) {
                (Some(mod_text), Some(now)) => find_inline(data, b, mod_text, &now.text, library.game_dir().as_deref()),
                _ => Vec::new(),
            };
            let game = (
                code_editor::Content::with_text(&b.was.text),
                b.now.as_ref().map(|now| code_editor::Content::with_text(&now.text)),
                b.now.as_ref().map_or_else(Diff::default, |now| diff::lines(&b.was.text, &now.text, true)),
            );
            (mod_text, initial, inline, game)
        };
        (self.was_pane, self.now_pane, self.game_diff) = (Some(game.0), game.1, game.2);
        self.mod_pane = mod_text.as_deref().map(code_editor::Content::with_text);
        self.mod_text = mod_text;
        self.inline = inline;
        self.initial = initial.clone();
        self.set_editor(&initial);
    }

    /// Forgets what described the AI's text, once the editor holds other text.
    fn clear_ai(&mut self) {
        self.notes.clear();
        self.warnings.clear();
        self.scripts.clear();
        self.problem = None;
        self.confirmed = false;
        self.ai_thinking.clear();
    }

    fn clear_panes(&mut self) {
        self.editor = None;
        self.mod_pane = None;
        self.was_pane = None;
        self.now_pane = None;
        self.diff = Diff::default();
        self.game_diff = Diff::default();
        self.change = None;
        self.inline.clear();
        self.close_inline();
        self.initial.clear();
    }

    /// Shows script `at` of the scripts the mod's copy differs on, its right
    /// side ready to edit.
    fn show_inline(&mut self, at: usize) {
        let Some(c) = self.inline.get(at) else { return };
        let edit = InlineEdit {
            editor: code_editor::Content::with_text(&c.right.text),
            name: inline_default_name(c),
            banner: None,
            running: None,
        };
        self.stop_inline();
        self.inline_open = Some(at);
        self.inline_edit = Some(edit);
    }

    fn close_inline(&mut self) {
        self.stop_inline();
        self.inline_open = None;
        self.inline_edit = None;
    }

    /// Cancels a running merge of the shown script and drops its answer.
    fn stop_inline(&mut self) {
        if let Some(cancel) = self.inline_edit.as_mut().and_then(|edit| edit.running.take()) {
            cancel.cancel();
        }
        self.inline_run = self.inline_run.wrapping_add(1);
    }

    /// Merges the shown script's two versions with the AI, off the UI
    /// thread; the answer replaces the editable side.
    fn merge_inline(&mut self, library: &Library) -> Task<Message> {
        let (Some(at), Some(edit)) = (self.inline_open, &mut self.inline_edit) else {
            return Task::none();
        };
        let Some(c) = self.inline.get(at) else { return Task::none() };
        if edit.running.is_some() {
            return Task::none();
        }
        let name = edit.name.trim().to_owned();
        let Some(path) = inline_scripts::file_path(&name) else {
            edit.banner = Some((t!("That script name is not a safe path"), true));
            return Task::none();
        };
        edit.banner = None;
        let cancel = ai::CancelToken::new();
        edit.running = Some(cancel.clone());
        self.inline_run = self.inline_run.wrapping_add(1);
        let run = self.inline_run;
        let sources = vec![
            Source {
                label: c.left.source_label.clone(),
                file: c.left.path.clone(),
                text: c.left.text.clone(),
            },
            Source {
                label: c.right.source_label.clone(),
                file: c.right.path.clone(),
                text: c.right.text.clone(),
            },
        ];
        let ctx = ai::MergeContext {
            category: "common/inline_scripts".into(),
            key: name,
            prints: vec![inline_print(&c.left), inline_print(&c.right)],
            ..Default::default()
        };
        let settings = library.settings.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    // The key lives in the system keyring; reading it can block.
                    let settings = settings.with_keyring().settings;
                    let provider = settings.ready_provider().ok_or_else(|| t!("Set up an AI provider in the settings first"))?;
                    ai::set_instructions(&settings.ai_instructions);
                    let checked = ai::merge_file_checked_cancellable(&provider, &ctx, &path, None, &sources, None, Some(&cancel), &mut |_| {})?;
                    checked.script.map_err(|e| tf!("The merge was rejected: {error}", error = e.as_str()))
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
            },
            move |result| Message::InlineMerged(run, result),
        )
    }

    /// Replaces the editor's text, clearing the selected difference. The
    /// cursor and the first visible line stay where they were.
    fn set_editor(&mut self, text: &str) {
        self.editor = Some(match &self.editor {
            Some(old) => rebuilt(old, text),
            None => code_editor::Content::with_text(text),
        });
        self.change = None;
        self.refresh_diff();
    }

    /// The text buffer behind one pane.
    fn content(&self, pane: Pane) -> Option<&code_editor::Content> {
        match pane {
            Pane::Mod => self.mod_pane.as_ref(),
            Pane::Editor => self.editor.as_ref(),
            Pane::Was => self.was_pane.as_ref(),
            Pane::Now => self.now_pane.as_ref(),
        }
    }

    fn content_mut(&mut self, pane: Pane) -> Option<&mut code_editor::Content> {
        match pane {
            Pane::Mod => self.mod_pane.as_mut(),
            Pane::Editor => self.editor.as_mut(),
            Pane::Was => self.was_pane.as_mut(),
            Pane::Now => self.now_pane.as_mut(),
        }
    }

    /// Runs `action` on a pane and, when that moved its view (typing, arrows,
    /// paging, dragging a selection past an edge as well as the wheel),
    /// scrolls the pane beside it along. Edits to the editor recompute the
    /// differences.
    fn act_on(&mut self, pane: Pane, action: text_editor::Action) {
        let edits = pane == Pane::Editor && action.is_edit();
        let before = self.content(pane).and_then(code_editor::Content::scroll_top);
        if let Some(content) = self.content_mut(pane) {
            content.perform(action);
        }
        if edits {
            self.refresh_diff();
        }
        let after = self.content(pane).and_then(code_editor::Content::scroll_top);
        if matches!((before, after), (Some(a), Some(b)) if (a - b).abs() > f32::EPSILON) {
            self.scroll_along(pane);
        }
    }

    /// Scrolls the other pane of the comparison to the lines beside the one
    /// at the top of pane `from`, following the diff between them so a block
    /// only one has doesn't push the rest out of step. Scrolling a buffer
    /// produces no action of its own, so there is no echo to guard against.
    fn scroll_along(&mut self, from: Pane) {
        let (rows, from_left, source, target) = match from {
            Pane::Editor => (&self.diff.rows, true, &self.editor, &mut self.mod_pane),
            Pane::Mod => (&self.diff.rows, false, &self.mod_pane, &mut self.editor),
            Pane::Was => (&self.game_diff.rows, true, &self.was_pane, &mut self.now_pane),
            Pane::Now => (&self.game_diff.rows, false, &self.now_pane, &mut self.was_pane),
        };
        if let (Some(source), Some(target)) = (source, target) {
            follow(rows, from_left, source, target);
        }
    }

    /// Repairs misplaced braces in the editor.
    fn lint_editor(&mut self) -> Notice {
        if self.busy {
            return None;
        }
        let category = self.current()?.1.category.clone();
        let text = self.editor.as_ref()?.text();
        let Some(repair) = drukhal_core::merge::lint::repair_nesting(&category, &text) else {
            return Some(if drukhal_core::paradox::script::parse(&text).is_ok() {
                (t!("No brace problems found"), false)
            } else {
                (t!("The braces couldn't be fixed automatically"), true)
            });
        };
        self.set_editor(&repair.text);
        self.scroll_along(Pane::Editor);
        let mut message = repair.fixes.join("; ");
        if !repair.damaged.is_empty() {
            let keys: Vec<&str> = repair.damaged.iter().map(|d| d.key.as_str()).collect();
            message.push_str(". ");
            message.push_str(&tf!("Check the nesting inside: {objects}", objects = keys.join(", ")));
        }
        Some((message, !repair.damaged.is_empty()))
    }

    fn refresh_diff(&mut self) {
        self.diff = match (&self.editor, &self.mod_text) {
            (Some(editor), Some(mod_text)) => diff::lines(&editor.text(), mod_text, true),
            _ => Diff::default(),
        };
        self.change = self.change.filter(|&c| c < self.diff.hunks.len());
    }

    /// The formatted report for the mod's author, ready for the clipboard.
    fn report(&self) -> Option<String> {
        let (data, b) = self.current()?;
        let (old, new) = data.versions.as_ref()?;
        Some(author_report(&AuthorReport {
            mod_name: data.names.get(b.mod_position)?,
            category: &b.category,
            key: &b.key,
            mod_file: &b.file,
            base_file: &b.now.as_ref()?.file,
            old_version: old,
            new_version: new,
            mod_text: self.mod_text.as_deref()?,
            base_text: &b.now.as_ref()?.text,
        }))
    }

    /// Sends the mod's copy and the editor's text to the configured tool;
    /// what it saves comes back to [`Message::MergeToolDone`].
    fn merge_tool(&mut self, library: &Library) -> (Task<Message>, Notice) {
        if self.tool_running || self.busy {
            return (Task::none(), None);
        }
        let command = library.settings.merge_tool.trim().to_owned();
        if command.is_empty() {
            return (Task::none(), Some((t!("Choose a merge tool in Preferences → Merging first"), true)));
        }
        let (Some((data, b)), Some(mod_text), Some(editor)) = (self.current(), &self.mod_text, &self.editor) else {
            return (Task::none(), None);
        };
        let Some((_, new)) = &data.versions else { return (Task::none(), None) };
        let request = crate::external_tool::Request {
            command: command.clone(),
            left_label: data.names.get(b.mod_position).cloned().unwrap_or_default(),
            left_text: mod_text.clone(),
            right_label: tf!("Stellaris {version}", version = new.as_str()),
            right_text: editor.text(),
            base: Some(b.was.text.clone()),
        };
        let (index, tool) = (self.selected, crate::external_tool::name(&command));
        self.tool_running = true;
        (
            crate::external_tool::run(request).map(move |result| Message::MergeToolDone(index, tool.clone(), result)),
            None,
        )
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
        let existing = library.patch.as_ref().and_then(|p| p.get(&b.category, &b.key)).map(|m| m.script.clone());
        let job = Job::new(data, b, &now, &mod_text, existing.as_deref(), library.game_dir());
        let index = self.selected;
        let settings = library.settings.clone();
        let cancel = CancelToken::new();
        let job_cancel = cancel.clone();
        let run = self.ai_thinking.start();
        self.ai_run = run;
        self.busy = true;
        self.error = None;
        self.cancel = Some(cancel);
        self.stopping = false;
        let (tx, rx) = mpsc::channel::<ai::Progress>();
        Task::stream(iced::stream::channel(
            32,
            move |mut out: iced::futures::channel::mpsc::Sender<Message>| async move {
                let job = tokio::task::spawn_blocking(move || {
                    let settings = settings.with_keyring().settings;
                    let provider = settings.ready_provider().ok_or_else(|| t!("Set up an AI provider in the settings first"))?;
                    ai::set_instructions(&settings.ai_instructions);
                    job.run(&provider, Some(&job_cancel), &mut |p| {
                        let _ = tx.send(p);
                    })
                });
                loop {
                    match rx.try_recv() {
                        Ok(progress) => {
                            let _ = out.send(Message::AiStream(index, run, progress)).await;
                            continue;
                        }
                        Err(mpsc::TryRecvError::Empty) | Err(mpsc::TryRecvError::Disconnected) => {}
                    }
                    if job.is_finished() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                while let Ok(progress) = rx.try_recv() {
                    let _ = out.send(Message::AiStream(index, run, progress)).await;
                }
                let result = job.await.unwrap_or_else(|_| Err(t!("The update failed")));
                let _ = out.send(Message::AiDone(index, run, result)).await;
            },
        ))
    }

    /// Reads every mod copy, works out the estimates, and opens the
    /// confirmation sheet. Nothing is sent yet.
    fn update_all(&mut self, library: &Library) -> (Task<Message>, Notice) {
        if self.preparing || self.batch.is_some() {
            return (Task::none(), None);
        }
        let Some(data) = self.data.clone() else { return (Task::none(), None) };
        let settings = library.settings.clone().with_keyring().settings;
        let Some(provider) = settings.ready_provider() else {
            return (Task::none(), Some((t!("Set up an AI provider in the settings first"), true)));
        };
        ai::set_instructions(&settings.ai_instructions);
        let chosen = update_all::included(&data.behind, |category, key| {
            library.merged(category, key)
                || data
                    .behind
                    .iter()
                    .position(|b| b.category == category && b.key == key)
                    .is_some_and(|i| is_acknowledged(library, &data, i))
        });
        if chosen.is_empty() {
            return (Task::none(), Some((t!("Every changed object is already in the patch"), false)));
        }
        let existing: HashMap<(String, String), String> = chosen
            .iter()
            .filter_map(|&i| {
                let b = &data.behind[i];
                library
                    .patch
                    .as_ref()
                    .and_then(|p| p.get(&b.category, &b.key))
                    .map(|m| ((b.category.clone(), b.key.clone()), m.script.clone()))
            })
            .collect();
        let game_dir = library.game_dir();
        let model = provider.model_name().to_owned();
        let parallel = settings.merges_at_once().clamp(1, chosen.len());
        let id = self.batch_id + 1;
        self.batch_id = id;
        self.preparing = true;
        let task = Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let mut jobs = Vec::new();
                    let mut indices = Vec::new();
                    let mut mod_texts = Vec::new();
                    let mut unreadable = Vec::new();
                    for i in chosen {
                        let b = &data.behind[i];
                        let Some(now) = b.now.clone() else { continue };
                        let read = data
                            .roots
                            .get(b.mod_position)
                            .and_then(|root| root.as_deref())
                            .and_then(|root| std::fs::read(root.join(&b.file)).ok())
                            .and_then(|bytes| source::extract(&b.category, &b.key, String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}')));
                        let Some(text) = read else {
                            unreadable.push((i, t!("The mod's copy couldn't be read, so it can't be updated here.")));
                            continue;
                        };
                        let old = existing.get(&(b.category.clone(), b.key.clone())).map(String::as_str);
                        jobs.push(Job::new(&data, b, &now, &text, old, game_dir.clone()));
                        indices.push(i);
                        mod_texts.push(text);
                    }
                    let estimate = jobs.iter().fold(Estimate::default(), |mut sum, job| {
                        sum += ai::estimate_update(&job.category, &job.key, &job.versions());
                        sum
                    });
                    Arc::new(BatchPlan {
                        jobs,
                        indices,
                        mod_texts,
                        estimate,
                        model,
                        parallel,
                        unreadable,
                        provider,
                    })
                })
                .await
                .ok()
            },
            move |plan| match plan {
                Some(plan) => Message::BatchPrepared(id, plan),
                None => Message::BatchFailed(id, t!("Could not prepare the updates")),
            },
        );
        (task, None)
    }

    /// Saves the editor's text to the merged patch.
    fn save(&mut self, library: &mut Library) -> Notice {
        let (_, b) = self.current()?;
        let Some(now) = b.now.clone() else {
            return Some((t!("This object was removed from Stellaris in this update."), true));
        };
        let Some(mod_text) = self.mod_text.clone() else {
            return Some((t!("The mod's copy couldn't be read, so it can't be updated here."), true));
        };
        if self.problem.is_some() && !self.confirmed {
            return Some((t!("This result failed validation. Use It Anyway to save it, or fix it by hand."), true));
        }
        let editor = self.editor.as_ref()?;
        let text = editor.text();
        let scripts = &self.scripts[..];
        let data = self.data.clone()?;
        let b = data.behind.get(self.selected)?;
        match save_update(library, &data, b, &now, &mod_text, &text, scripts) {
            Ok(message) => {
                self.error = None;
                self.initial = text.clone();
                Some((message, false))
            }
            Err(e) => Some((e, true)),
        }
    }

    /// Acknowledges keeping the mod's copy as-is against the current vanilla
    /// version without writing a redundant patch file.
    fn keep_as_is(&mut self, library: &mut Library) -> Notice {
        let data = self.data.clone()?;
        let b = data.behind.get(self.selected)?;
        let Some(now) = b.now.clone() else {
            return Some((t!("This object was removed from Stellaris in this update."), true));
        };
        let Some(mod_text) = self.mod_text.clone() else {
            return Some((t!("The mod's copy couldn't be read, so it can't be updated here."), true));
        };
        let id = data.ids.get(b.mod_position).cloned().unwrap_or_default();
        let name = data.names.get(b.mod_position).cloned().unwrap_or_default();
        let prints = vec![Print::new(VANILLA, "Vanilla", &now.file, &now.text), Print::new(&id, &name, &b.file, &mod_text)];
        if let Err(e) = library.ignore_with_prints(ack_key(&b.category, &b.key), prints) {
            return Some((e, true));
        }
        let mod_hash = patch::fingerprint(&mod_text);
        let redundant = library
            .patch
            .as_ref()
            .and_then(|p| p.get(&b.category, &b.key))
            .filter(|m| patch::fingerprint(&m.script) == mod_hash)
            .map(|m| m.file.clone());
        if let Some(existing_file) = redundant
            && let Err(e) = library.remove_merge(Some(&(b.category.clone(), b.key.clone())), &existing_file)
        {
            return Some((e, true));
        }
        self.error = None;
        self.initial = mod_text.clone();
        self.set_editor(&mod_text);
        self.clear_ai();
        Some((t!("Kept the mod's copy as-is — no patch file needed"), false))
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let Some(data) = &self.data else {
            return placeholder(
                p,
                if self.loading {
                    t!("Comparing the game with your mods…")
                } else {
                    t!("Changed by the Game Update")
                },
                t!("Scan the load order to find objects your mods replace that a game update changed."),
            );
        };
        if data.behind.is_empty() {
            let about = match &data.versions {
                Some((old, new)) => tf!(
                    "Nothing to do: between Stellaris {old} and {new}, the update left every object your mods replace alone.",
                    old = old.as_str(),
                    new = new.as_str()
                ),
                None => t!(
                    "The app saves a copy of the game's objects at each scan. Once Stellaris updates, the objects the update changed that your mods replace will be listed here."
                ),
            };
            return placeholder(p, t!("No objects left behind by the update"), about);
        }
        row![self.list(library, p, data), self.detail(library, p, data)].spacing(12).height(Fill).into()
    }

    fn list<'a>(&'a self, library: &'a Library, p: &'a Palette, data: &'a Data) -> Element<'a, Message> {
        let rows = column(data.behind.iter().enumerate().map(|(i, b)| {
            let selected = i == self.selected;
            let mod_name = data.names.get(b.mod_position).cloned().unwrap_or_default();
            let saved = library.merged(&b.category, &b.key);
            let acked = !saved && is_acknowledged(library, data, i);
            let status: Element<'a, Message> = match (&b.now, saved, acked) {
                (None, _, _) => chip(t!("Removed"), p.warning),
                (Some(_), true, _) => chip(t!("In patch"), p.success),
                (Some(_), false, true) => chip(t!("Kept as-is"), p.success),
                (Some(_), false, false) => chip(t!("Open"), p.accent),
            };
            let subtitle = match &b.now {
                Some(_) => format!("{} · {mod_name}", b.category),
                None => tf!("Removed from the game · {mod_name}", mod_name = mod_name.as_str()),
            };
            button(
                row![
                    container(space())
                        .width(4)
                        .height(40)
                        .style(move |_| surface(if selected { p.accent } else { p.outline }, p.accent, 2.0)),
                    column![
                        text(b.key.as_str()).font(MONO).size(13).wrapping(text::Wrapping::Glyph),
                        text(subtitle).size(11).color(c(p.muted)).wrapping(text::Wrapping::Glyph)
                    ]
                    .spacing(4)
                    .width(Fill),
                    status,
                ]
                .spacing(10)
                .align_y(iced::Center),
            )
            .width(Fill)
            .padding([8, 10])
            .on_press_maybe((!self.busy).then_some(Message::Select(i)))
            .style(move |_, s| if selected { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
            .into()
        }))
        .spacing(4);
        let versions = data
            .versions
            .as_ref()
            .map_or_else(String::new, |(old, new)| tf!("Stellaris {old} → {new}", old = old.as_str(), new = new.as_str()));
        let left = data.behind.iter().enumerate().any(|(i, b)| b.now.is_some() && !is_addressed(library, data, i));
        let all = row![
            button(
                row![icon(icons::AI, 18, p.on_accent), text(t!("Update All with AI")).size(14).color(c(p.on_accent))]
                    .spacing(8)
                    .align_y(iced::Center)
            )
            .width(Fill)
            .padding([10, 14])
            .on_press_maybe((left && !self.busy && !self.preparing && self.batch.is_none()).then_some(Message::UpdateAll))
            .style(move |_, s| pill(p.accent, p.on_accent, s)),
        ];
        let note: Element<'a, Message> = if self.preparing {
            text(t!("Reading the mods and counting the AI calls…")).size(11).color(c(p.muted)).into()
        } else {
            space().into()
        };
        container(
            column![
                row![
                    text(tnf!("{count} object", "{count} objects", count = data.behind.len())).size(20),
                    space().width(Fill),
                    text(versions).font(MONO).size(11).color(c(p.muted))
                ]
                .align_y(iced::Center),
                text(t!("These mods still load their own copy of an object the base game changed."))
                    .size(12)
                    .color(c(p.muted)),
                all,
                note,
                scrollable(rows).id(list_id()).height(Fill),
            ]
            .spacing(10),
        )
        .width(360)
        .height(Fill)
        .padding(14)
        .style(move |_| surface(p.container_low, p.on_window, 28.0))
        .into()
    }

    fn detail<'a>(&'a self, library: &'a Library, p: &'a Palette, data: &'a Data) -> Element<'a, Message> {
        let Some(b) = data.behind.get(self.selected) else {
            return placeholder(p, String::new(), String::new());
        };
        let mod_name = data.names.get(b.mod_position).cloned().unwrap_or_default();
        let (old_version, new_version) = match &data.versions {
            Some((old, new)) => (old.clone(), new.clone()),
            None => (String::new(), String::new()),
        };
        let saved = library.merged(&b.category, &b.key);
        let acked = !saved && is_acknowledged(library, data, self.selected);
        let head = row![
            column![text(b.category.as_str()).size(12).color(c(p.accent)), text(b.key.as_str()).font(MONO).size(24)]
                .spacing(2)
                .width(Fill),
            chip(mod_name.clone(), p.accent),
            icon(icons::NEXT, 14, p.muted),
            chip(tf!("Stellaris {version}", version = new_version.as_str()), p.success),
            if saved {
                filled_chip(t!("Updated in the patch"), p.accent, p.on_accent)
            } else if acked {
                filled_chip(t!("Kept as-is"), p.success, p.on_success)
            } else {
                space().into()
            },
        ]
        .spacing(8)
        .align_y(iced::Center)
        .padding([0, 8]);
        let about = match (&b.now, &self.mod_text) {
            (None, _) => note(p, t!("This object was removed from Stellaris in this update."), p.warning),
            (Some(_), None) => note(p, t!("The mod's copy couldn't be read, so it can't be updated here."), p.warning),
            (Some(_), Some(_)) => note(
                p,
                tf!(
                    "{mod_name} still uses its own copy, from {file}.",
                    mod_name = mod_name.as_str(),
                    file = b.file.as_str()
                ),
                p.accent,
            ),
        };
        let mut notes = column![about].spacing(6);
        if !self.notes.trim().is_empty() {
            notes = notes.push(note(p, tf!("Notes from the model: {notes}", notes = self.notes.trim()), p.success));
        }
        if !self.scripts.is_empty() {
            notes = notes.push(note(
                p,
                tnf!(
                    "{count} inline script updated with this object",
                    "{count} inline scripts updated with this object",
                    count = self.scripts.len()
                ),
                p.success,
            ));
        }
        if !self.warnings.is_empty() {
            notes = notes.push(note(
                p,
                tf!(
                    "Not found in Stellaris {version} or the mod's copy: {keys}. Check these before saving.",
                    version = new_version.as_str(),
                    keys = self.warnings.join(", ")
                ),
                p.warning,
            ));
        }
        if let Some(problem) = &self.problem {
            let message = if self.confirmed {
                tf!(
                    "You chose to use a result that failed validation: {problem}. Check it before saving.",
                    problem = problem.as_str()
                )
            } else {
                tf!(
                    "The model's result failed validation: {problem}. It is shown as a draft only. Fix it by hand, use it anyway, or discard it.",
                    problem = problem.as_str()
                )
            };
            notes = notes.push(note(p, message, p.error));
        }
        if let Some(error) = &self.error {
            notes = notes.push(note(p, error.clone(), p.error));
        }
        if data.unreadable > 0 {
            notes = notes.push(note(
                p,
                tnf!(
                    "{count} object was skipped because a mod's file couldn't be read",
                    "{count} objects were skipped because a mod's file couldn't be read",
                    count = data.unreadable
                ),
                p.warning,
            ));
        }
        let was_title = tf!("Stellaris {version}", version = old_version.as_str());
        let now_title = tf!("Stellaris {version}", version = new_version.as_str());
        let static_pair = |now: &'a Saved| -> Element<'a, Message> {
            row![
                code_pane(p, was_title.clone(), b.was.file.clone(), &b.was.text, Fill),
                code_pane(p, now_title.clone(), now.file.clone(), &now.text, Fill)
            ]
            .spacing(12)
            .height(Fill)
            .into()
        };
        let body: Element<'a, Message> = match (&b.now, &self.mod_text) {
            (None, _) => row![
                code_pane(p, was_title.clone(), b.was.file.clone(), &b.was.text, Fill),
                code_pane(p, now_title.clone(), t!("Removed from the game"), "", Fill)
            ]
            .spacing(12)
            .height(Fill)
            .into(),
            (Some(now), Some(_)) if self.show_game_changes => match (&self.was_pane, &self.now_pane) {
                (Some(was_pane), Some(now_pane)) => {
                    let was_tints = tints(&self.game_diff, was_pane.line_count(), false, None);
                    let now_tints = tints(&self.game_diff, now_pane.line_count(), true, None);
                    let was_bars = tool_ui::diff_gutter_bars(&self.game_diff, was_pane.line_count(), false, None, p);
                    let now_bars = tool_ui::diff_gutter_bars(&self.game_diff, now_pane.line_count(), true, None, p);
                    row![
                        container(pane(
                            p,
                            was_title.clone(),
                            b.was.file.clone(),
                            was_pane,
                            was_tints,
                            was_bars,
                            Vec::new(),
                            false,
                            Pane::Was,
                            |a| Message::GamePaneAction(0, a),
                        ))
                        .width(Length::FillPortion(1)),
                        container(pane(
                            p,
                            now_title.clone(),
                            now.file.clone(),
                            now_pane,
                            now_tints,
                            now_bars,
                            Vec::new(),
                            false,
                            Pane::Now,
                            |a| Message::GamePaneAction(1, a),
                        ))
                        .width(Length::FillPortion(1)),
                    ]
                    .spacing(12)
                    .height(Fill)
                    .into()
                }
                _ => static_pair(now),
            },
            (Some(now), Some(_)) => match (&self.mod_pane, &self.editor) {
                (Some(mod_pane), Some(editor)) => {
                    let mod_tints = tints(&self.diff, mod_pane.line_count(), true, self.change);
                    let edit_tints = tints(&self.diff, editor.line_count(), false, self.change);
                    let mod_bars = tool_ui::diff_gutter_bars(&self.diff, mod_pane.line_count(), true, self.change, p);
                    let edit_bars = tool_ui::diff_gutter_bars(&self.diff, editor.line_count(), false, self.change, p);
                    let mod_inline = if self.busy {
                        Vec::new()
                    } else {
                        tool_ui::diff_inline_actions(&self.diff, mod_pane.line_count(), p)
                    };
                    let title = if saved { t!("Updated in the merged patch") } else { t!("Updated copy") };
                    row![
                        container(pane(
                            p,
                            mod_name.clone(),
                            b.file.clone(),
                            mod_pane,
                            mod_tints,
                            mod_bars,
                            mod_inline,
                            !self.busy,
                            Pane::Mod,
                            Message::ModPaneAction,
                        ))
                        .width(Length::FillPortion(1)),
                        container(pane(
                            p,
                            title,
                            now.file.clone(),
                            editor,
                            edit_tints,
                            edit_bars,
                            Vec::new(),
                            false,
                            Pane::Editor,
                            Message::EditorAction,
                        ))
                        .width(Length::FillPortion(1)),
                    ]
                    .spacing(12)
                    .height(Fill)
                    .into()
                }
                _ => static_pair(now),
            },
            (Some(now), None) => static_pair(now),
        };
        let has_mod = self.mod_text.is_some() && b.now.is_some();
        let can_save = has_mod && self.editor.is_some() && (self.problem.is_none() || self.confirmed);
        let mut actions = row![
            button(
                row![
                    icon(icons::AI, 18, p.on_accent),
                    text(if self.busy {
                        if self.stopping { t!("Stopping…") } else { t!("Updating…") }
                    } else {
                        t!("Update with AI")
                    })
                    .size(14)
                    .color(c(p.on_accent))
                ]
                .spacing(8)
                .align_y(iced::Center)
            )
            .padding([10, 18])
            .on_press_maybe((has_mod && !self.busy).then_some(Message::UpdateAi))
            .style(move |_, s| pill(p.accent, p.on_accent, s)),
            button(text(t!("Stop")).size(13))
                .padding([10, 16])
                .on_press_maybe(self.busy.then_some(Message::StopAi))
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
            button(text(t!("Keep as is (the mod's version)")).size(13))
                .padding([10, 16])
                .on_press_maybe(has_mod.then_some(Message::KeepAsIs))
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
        ];
        if self.problem.is_some() && !self.confirmed {
            actions = actions.push(
                button(text(t!("Use It Anyway")).size(13))
                    .padding([10, 16])
                    .on_press(Message::UseAnyway)
                    .style(move |_, s| pill(p.warning, p.on_warning, s)),
            );
        }
        actions = actions
            .push(
                button(text(t!("Save to Merged Patch")).size(13))
                    .padding([10, 16])
                    .on_press_maybe(can_save.then_some(Message::Save))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
            )
            .push(space().width(Fill))
            .push(tip(
                p,
                button(icon(icons::LINK, 16, p.on_window))
                    .padding([8, 10])
                    .on_press_maybe(has_mod.then_some(Message::CopyReport))
                    .style(move |_, s| ghost(p.on_window, s)),
                t!("Copy a formatted report for the mod author to clipboard"),
            ))
            .push(tip(
                p,
                button(
                    text(if self.tool_running {
                        t!("Waiting for merge tool…")
                    } else {
                        t!("Merge Tool…")
                    })
                    .size(12),
                )
                .padding([8, 12])
                .on_press_maybe((has_mod && !self.tool_running && !self.busy).then_some(Message::MergeTool))
                .style(move |_, s| ghost(p.on_window, s)),
                t!("Open in your external merge tool to resolve differences manually"),
            ))
            .push(tip(
                p,
                button(icon(icons::REFRESH, 16, p.on_window))
                    .padding([8, 10])
                    .on_press_maybe((has_mod && !self.busy).then_some(Message::Revert))
                    .style(move |_, s| ghost(p.on_window, s)),
                t!("Revert edits to initial version"),
            ))
            .push(tip(
                p,
                button(text(t!("Use Mod's Version")).size(12))
                    .padding([8, 12])
                    .on_press_maybe(has_mod.then_some(Message::UseModVersion))
                    .style(move |_, s| ghost(p.on_window, s)),
                t!("Reset editor to the mod's version"),
            ))
            .push(tip(
                p,
                button(text(t!("Use Game's Version")).size(12))
                    .padding([8, 12])
                    .on_press_maybe(has_mod.then_some(Message::UseGameVersion))
                    .style(move |_, s| ghost(p.on_window, s)),
                t!("Reset editor to the new base game version"),
            ))
            .push(
                button(
                    text(if self.show_game_changes {
                        t!("Compare with the mod's copy")
                    } else {
                        t!("Game Changes")
                    })
                    .size(12),
                )
                .padding([8, 12])
                .on_press(Message::ToggleGameChanges)
                .style(move |_, s| ghost(p.on_window, s)),
            );
        let actions = actions.spacing(8).align_y(iced::Center);
        let actions = container(actions)
            .padding(14)
            .width(Fill)
            .style(move |_| surface(p.container_high, p.on_window, 28.0));
        let mut page = column![head, notes].spacing(12).width(Fill);
        if has_mod && !self.show_game_changes {
            page = page.push(self.change_bar(p));
        }
        page = page.push(body);
        if let Some(thinking) = tool_ui::reasoning_pane(
            p,
            &self.ai_thinking,
            self.busy,
            self.stopping,
            thinking_id(),
            t!("AI update finished"),
            Message::ToggleThinking,
            Some(Message::StopAi),
            Message::ThinkingScrolled,
        ) {
            page = page.push(thinking);
        }
        page.push(actions).into()
    }

    /// Steps through the differences and takes the selected one.
    fn change_bar<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let total = self.diff.hunks.len();
        let count = match (total, self.change) {
            (0, _) => t!("No differences"),
            (total, Some(at)) => tf!("Difference {number} of {total}", number = at + 1, total = total),
            (total, None) => tnf!("{count} difference", "{count} differences", count = total),
        };
        let nav = |glyph: &'static [u8], by: isize| {
            button(icon(glyph, 14, p.on_window))
                .padding([4, 8])
                .on_press_maybe((total > 0).then_some(Message::StepChange(by)))
                .style(move |_, s| ghost(p.on_window, s))
        };
        let take = button(text(t!("Take Change")).size(12))
            .padding([5, 10])
            .on_press_maybe((self.change.is_some() && !self.busy).then_some(Message::TakeChange))
            .style(move |_, s| pill(p.container_high, p.on_window, s));
        let mut bar = row![
            nav(icons::UP, -1),
            nav(icons::DOWN_ARROW, 1),
            text(count).size(12).color(c(p.muted)),
            tip(p, take, t!("Copy the highlighted difference from the mod's version into the editable result"))
        ]
        .spacing(6)
        .align_y(iced::Center);
        if !self.inline.is_empty() {
            let open = button(text(tnf!("Inline Script ({count})", "Inline Scripts ({count})", count = self.inline.len())).size(12))
                .padding([5, 10])
                .on_press(Message::OpenInline)
                .style(move |_, s| pill(p.container_high, p.on_window, s));
            bar = bar.push(space().width(Fill)).push(tip(
                p,
                open,
                t!("Compare the inline script files that differ or were replaced between the mod and the base game"),
            ));
        }
        bar.padding([0, 8]).into()
    }

    /// The estimate, the run, each result and the summary, over the page.
    pub fn overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        if self.menu.is_some() {
            return self.menu_view(p);
        }
        if self.inline_open.is_some() {
            return self.inline_overlay(p);
        }
        let batch = self.batch.as_ref()?;
        let id = batch.id;
        let (title, body, buttons): (String, Element<'a, Message>, Element<'a, Message>) = match batch.phase {
            Phase::Confirm => {
                let calls = tnf!("{count} AI call", "{count} AI calls", count = batch.plan.jobs.len());
                let intro = tf!(
                    "Each object is sent to {model} on its own, up to {parallel} at a time. Nothing is saved until you have looked at each result.",
                    model = batch.plan.model.as_str(),
                    parallel = batch.plan.parallel
                );
                let tokens = tf!(
                    "{calls} · about {input} tokens in, {low}–{high} out",
                    calls = calls.as_str(),
                    input = tokens(batch.plan.estimate.input),
                    low = tokens(batch.plan.estimate.output_low),
                    high = tokens(batch.plan.estimate.output_high)
                );
                let price = match batch.price {
                    Some(price) => tf!(
                        "Estimated cost: {low} to {high}, depending on how much the model thinks. Prices: {input} per million tokens in, {output} out.",
                        low = format!("${:.2}", price.cost(batch.plan.estimate.input, batch.plan.estimate.output_low)),
                        high = format!("${:.2}", price.cost(batch.plan.estimate.input, batch.plan.estimate.output_high)),
                        input = format!("${:.3}", price.input),
                        output = format!("${:.3}", price.output)
                    ),
                    None => t!("The provider doesn't publish this model's price, so the cost can't be estimated."),
                };
                let mut body = column![text(intro).size(13), text(tokens).size(13).color(c(p.accent)), note(p, price, p.muted)].spacing(10);
                if !batch.plan.unreadable.is_empty() {
                    body = body.push(note(
                        p,
                        tnf!(
                            "{count} object can't be read and will be skipped",
                            "{count} objects can't be read and will be skipped",
                            count = batch.plan.unreadable.len()
                        ),
                        p.warning,
                    ));
                }
                (
                    tnf!(
                        "Update {count} Object with AI?",
                        "Update {count} Objects with AI?",
                        count = batch.plan.jobs.len()
                    ),
                    body.into(),
                    row![
                        button(text(t!("Cancel")).size(14))
                            .padding([10, 18])
                            .on_press(Message::BatchClose(id))
                            .style(move |_, s| ghost(p.on_window, s)),
                        button(text(t!("Update All")).size(14))
                            .padding([10, 18])
                            .on_press(Message::BatchConfirm(id))
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    ]
                    .spacing(8)
                    .into(),
                )
            }
            Phase::Running => {
                let total = batch.plan.jobs.len();
                let done = batch.done.min(total);
                let width = 660.0 * done as f32 / total.max(1) as f32;
                let body = column![
                    row![
                        container(space()).width(width).height(8).style(move |_| surface(p.success, p.success, 4.0)),
                        container(space())
                            .width(Fill)
                            .height(8)
                            .style(move |_| surface(p.container_high, p.container_high, 4.0))
                    ]
                    .spacing(2),
                    text(tf!("{done} of {total} done", done = done, total = total)).size(13).color(c(p.muted)),
                    note(p, t!("You can stop the run; the results already in will still be shown for review."), p.muted),
                ]
                .spacing(12);
                (
                    t!("Update All with AI"),
                    body.into(),
                    row![
                        button(text(if batch.stopping { t!("Stopping…") } else { t!("Stop") }).size(14))
                            .padding([10, 18])
                            .on_press_maybe((!batch.stopping).then_some(Message::BatchStop(id)))
                            .style(move |_, s| pill(p.container_high, p.on_window, s))
                    ]
                    .into(),
                )
            }
            Phase::Review => {
                let (position, done, mod_text) = review_item(batch)?;
                let index = batch.plan.indices.get(*position).copied().unwrap_or_default();
                let data = self.data.as_deref();
                let b = data.and_then(|d| d.behind.get(index));
                let mod_name = b.and_then(|b| data?.names.get(b.mod_position).cloned()).unwrap_or_default();
                let (left_title, left_file) = b.map(|b| (mod_name, b.file.clone())).unwrap_or_else(|| (t!("Mod"), String::new()));
                let right_file = b.and_then(|b| b.now.as_ref()).map(|now| now.file.clone()).unwrap_or_default();
                let mut notes = column![note(p, tf!("Notes from the model: {notes}", notes = done.notes.trim()), p.success)].spacing(6);
                if !done.scripts.is_empty() {
                    notes = notes.push(note(
                        p,
                        tnf!(
                            "{count} inline script updated with this object",
                            "{count} inline scripts updated with this object",
                            count = done.scripts.len()
                        ),
                        p.success,
                    ));
                }
                if !done.warnings.is_empty() {
                    notes = notes.push(note(
                        p,
                        tf!(
                            "Not found in Stellaris {version} or the mod's copy: {keys}. Check these before saving.",
                            version = batch.plan.jobs[*position].version.as_str(),
                            keys = done.warnings.join(", ")
                        ),
                        p.warning,
                    ));
                }
                if let Some(problem) = &batch.problem {
                    notes = notes.push(note(p, problem.clone(), p.error));
                }
                let body = column![
                    text(tnf!(
                        "{n} of {total} objects to review",
                        "{n} of {total} objects to review",
                        n = batch.at + 1,
                        total = batch.ready.len()
                    ))
                    .size(12)
                    .color(c(p.muted)),
                    notes,
                    row![
                        container(code_pane(p, left_title, left_file, mod_text, Fill)).width(Length::FillPortion(1)),
                        container(code_pane(p, t!("Updated Copy"), right_file, &done.script, Fill)).width(Length::FillPortion(1)),
                    ]
                    .spacing(12)
                    .height(360),
                ]
                .spacing(10);
                (
                    b.map(|b| b.key.clone()).unwrap_or_else(|| t!("Update All with AI")),
                    body.into(),
                    row![
                        button(text(t!("Close")).size(14))
                            .padding([10, 18])
                            .on_press(Message::BatchClose(id))
                            .style(move |_, s| ghost(p.on_window, s)),
                        button(text(t!("Skip")).size(14))
                            .padding([10, 18])
                            .on_press(Message::BatchSkip(id))
                            .style(move |_, s| ghost(p.on_window, s)),
                        button(text(t!("Save to Merged Patch")).size(14))
                            .padding([10, 18])
                            .on_press(Message::BatchSave(id))
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    ]
                    .spacing(8)
                    .into(),
                )
            }
            Phase::Summary => {
                let batch_summary = batch_summary(batch);
                let mut body = column![note(p, batch_summary, p.success)].spacing(8);
                if !batch.failed.is_empty() {
                    body = body.push(text(t!("These objects could not be updated in the batch.")).size(12).color(c(p.muted)));
                    for (index, message) in &batch.failed {
                        let key = self.data.as_ref().and_then(|d| d.behind.get(*index)).map(|b| b.key.clone()).unwrap_or_default();
                        body = body.push(note(p, tf!("{key}: {message}", key = key.as_str(), message = message.as_str()), p.warning));
                    }
                }
                (
                    t!("Update All with AI"),
                    scrollable(body).height(Fill).into(),
                    row![
                        button(text(t!("Done")).size(14))
                            .padding([10, 18])
                            .on_press(Message::BatchClose(id))
                            .style(move |_, s| pill(p.accent, p.on_accent, s))
                    ]
                    .into(),
                )
            }
        };
        Some(sheet(p, title, body, buttons, Message::BatchClose(id)))
    }

    /// A pane's text actions, where it was right-clicked. Only the editor
    /// can be cut into, pasted into or linted.
    fn menu_view<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let (pane, at) = self.menu?;
        let editable = pane == Pane::Editor && !self.busy;
        let has_selection = self.content(pane).is_some_and(|content| content.selection().is_some());
        let item = |label: String, message: Message| {
            button(text(label).size(14).width(Fill))
                .width(Fill)
                .padding([9, 12])
                .on_press(message)
                .style(move |_, s| ghost(p.on_window, s))
        };
        let mut items = column![].spacing(2);
        if editable && has_selection {
            items = items.push(item(t!("Cut"), Message::MenuCut));
        }
        if has_selection {
            items = items.push(item(t!("Copy"), Message::MenuCopy(pane)));
        }
        if editable {
            items = items.push(item(t!("Paste"), Message::MenuPaste));
        }
        items = items.push(item(t!("Select all"), Message::MenuSelectAll(pane)));
        if editable {
            items = items.push(item(t!("Lint this"), Message::MenuLint));
        }
        let card = container(items).padding(6).width(260).style(move |_| container::Style {
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.35),
                offset: Vector::new(0.0, 8.0),
                blur_radius: 24.0,
            },
            ..surface(p.container_high, p.on_window, 28.0)
        });
        let away = mouse_area(container(space()).width(Fill).height(Fill))
            .on_press(Message::CloseMenu)
            .on_right_press(Message::CloseMenu);
        Some(stack![away, pin(card).x(at.x).y(at.y).width(Fill).height(Fill)].into())
    }

    /// The inline scripts the mod and the game differ on, with the shown
    /// one's version editable: merge it with AI, then save it under a
    /// script name.
    fn inline_overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let at = self.inline_open?;
        let edit = self.inline_edit.as_ref()?;
        let comparison = self.inline.get(at)?;
        let picks = row(self.inline.iter().enumerate().map(|(i, c)| {
            button(text(c.left.name.as_str()).font(MONO).size(12))
                .padding([6, 12])
                .on_press(Message::SelectInline(i))
                .style(move |_, s| if i == at { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
                .into()
        }))
        .spacing(6);
        let left = code_pane(
            p,
            comparison.left.source_label.clone(),
            comparison.left.path.clone(),
            &comparison.left.text,
            Fill,
        );
        let running = edit.running.is_some();
        let editor = code_editor(&edit.editor)
            .on_action(Message::InlineAction)
            .key_binding(move |press| {
                let key = normalized(&press.key, press.physical_key, press.modifiers);
                match (key.as_ref(), press.modifiers) {
                    (keyboard::Key::Character(ch), m) if m.alt() && !m.command() && ch.eq_ignore_ascii_case("m") => {
                        Some(text_editor::Binding::Custom(Message::InlineMerge))
                    }
                    (keyboard::Key::Character(ch), m) if m.command() && !m.alt() && !running && ch.eq_ignore_ascii_case("s") => {
                        Some(text_editor::Binding::Custom(Message::InlineSave))
                    }
                    _ => text_editor::Binding::from_key_press(press),
                }
            })
            .font(MONO)
            .size(12.5)
            .wrapping(text::Wrapping::None)
            .padding(10)
            .height(Fill)
            .line_numbers(true)
            .gutter_style(c(p.container), c(p.outline.mix(p.window, 0.5)), c(p.muted))
            .style(move |_, _| text_editor::Style {
                background: Background::Color(c(p.window)),
                border: Border {
                    radius: 20.0.into(),
                    width: 1.0,
                    color: alpha(p.outline, 0.4),
                },
                placeholder: c(p.muted),
                value: c(p.on_window),
                selection: c(p.secondary),
            })
            .highlight_with::<ClausewitzHighlighter>(ClausewitzSettings::from_palette(p), clausewitz_highlight::format);
        let right = column![
            column![
                text(comparison.right.source_label.as_str()).size(14),
                text(comparison.right.path.as_str()).font(MONO).size(11).color(c(p.muted))
            ]
            .spacing(2),
            container(editor).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 20.0)),
        ]
        .spacing(10);
        let panes = row![container(left).width(Length::FillPortion(1)), container(right).width(Length::FillPortion(1))]
            .spacing(12)
            .height(Fill);
        let merge = if running {
            button(text(t!("Stop")).size(14))
                .padding([10, 18])
                .on_press(Message::InlineStop)
                .style(move |_, s| pill(p.container, p.on_window, s))
        } else {
            button(
                row![icon(icons::AI, 18, p.on_accent), text(t!("Merge with AI")).size(14).color(c(p.on_accent))]
                    .spacing(8)
                    .align_y(iced::Center),
            )
            .padding([10, 18])
            .on_press(Message::InlineMerge)
            .style(move |_, s| pill(p.accent, p.on_accent, s))
        };
        let save = button(text(t!("Save to Patch")).size(14))
            .padding([10, 18])
            .on_press_maybe((!running).then_some(Message::InlineSave))
            .style(move |_, s| pill(p.container, p.on_window, s));
        let name = text_input(&t!("Save as script name"), &edit.name)
            .on_input(Message::InlineName)
            .padding([8, 12])
            .style(move |_, s| crate::style::input_field(p, s));
        let banner: Element<'a, Message> = match &edit.banner {
            Some((message, failed)) => text(message.as_str()).size(12).color(c(if *failed { p.error } else { p.muted })).into(),
            None if running => text(t!("Merging…")).size(12).color(c(p.muted)).into(),
            None => space().into(),
        };
        let body = column![
            scrollable(picks).direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::default())),
            panes,
            row![name, merge, save].spacing(8).align_y(iced::Center),
            banner,
        ]
        .spacing(10);
        let title = tnf!("Inline Script ({count})", "Inline Scripts ({count})", count = self.inline.len());
        Some(sheet(
            p,
            title,
            body.into(),
            row![
                button(text(t!("Close")).size(14))
                    .padding([10, 18])
                    .on_press(Message::CloseInline)
                    .style(move |_, s| pill(p.accent, p.on_accent, s))
            ]
            .into(),
            Message::CloseInline,
        ))
    }
}

/// A sheet over the page: a card with a title, a body and its buttons, on a
/// scrim that closes it when pressed.
fn sheet<'a>(p: &'a Palette, title: String, body: Element<'a, Message>, buttons: Element<'a, Message>, close: Message) -> Element<'a, Message> {
    let card = container(
        column![
            text(title).size(22),
            container(body).height(Fill),
            row![space().width(Fill), buttons].spacing(8)
        ]
        .spacing(14),
    )
    .padding(22)
    .width(800)
    .height(620)
    .style(move |_| surface(p.container_high, p.on_window, 28.0));
    let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
        background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
        ..Default::default()
    }))
    .on_press(close);
    stack![scrim, container(opaque(card)).center(Fill)].into()
}

/// A button's explanation, shown above it on hover.
fn tip<'a>(p: &'a Palette, content: impl Into<Element<'a, Message>>, label: String) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(label).size(12))
            .padding([6, 10])
            .style(move |_| surface(p.container_high, p.on_window, 20.0)),
        tooltip::Position::Top,
    )
    .into()
}

fn thinking_id() -> iced::widget::Id {
    iced::widget::Id::new("behind-thinking")
}

/// One version of the text in a read-only or editable code editor, with a
/// background behind the lines that differ.
#[allow(clippy::too_many_arguments)]
fn pane<'a>(
    p: &'a Palette,
    title: String,
    subtitle: String,
    content: &'a code_editor::Content,
    lines: Vec<Tint>,
    bars: Vec<Option<Color>>,
    inline_actions: Vec<Option<code_editor::InlineAction>>,
    allow_inline: bool,
    which: Pane,
    on_action: impl Fn(text_editor::Action) -> Message + 'a,
) -> Element<'a, Message> {
    let editor = code_editor(content)
        .on_action(on_action)
        .on_right_click(move |_| Message::OpenMenu(which))
        .key_binding(|press| {
            if chord(normalized(&press.key, press.physical_key, press.modifiers).as_ref(), press.modifiers).is_some() {
                None
            } else {
                text_editor::Binding::from_key_press(press)
            }
        })
        .font(MONO)
        .size(12.5)
        .wrapping(text::Wrapping::None)
        .padding(10)
        .height(Fill)
        .line_numbers(true)
        .gutter_style(c(p.container), c(p.outline.mix(p.window, 0.5)), c(p.muted))
        .gutter_bars(bars)
        .inline_actions(inline_actions)
        .style(move |_, _| text_editor::Style {
            background: Background::Color(c(p.window)),
            border: Border {
                radius: 20.0.into(),
                width: 1.0,
                color: alpha(p.outline, 0.4),
            },
            placeholder: c(p.muted),
            value: c(p.on_window),
            selection: c(p.secondary),
        })
        .line_backgrounds(lines.into_iter().map(|tint| tint.color(p)).collect());
    let editor = if allow_inline {
        editor.on_inline_action(Message::InlineHunkAction)
    } else {
        editor
    }
    .highlight_with::<ClausewitzHighlighter>(ClausewitzSettings::from_palette(p), clausewitz_highlight::format);
    column![
        column![text(title).size(14), text(subtitle).font(MONO).size(11).color(c(p.muted))].spacing(2),
        container(editor).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 20.0)),
    ]
    .spacing(10)
    .into()
}

/// Why one line of a pane has a background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tint {
    Plain,
    /// The other version doesn't have this line.
    Differs,
    /// In the selected difference.
    Change,
}

impl Tint {
    fn color(self, p: &Palette) -> Option<Color> {
        match self {
            Self::Plain => None,
            Self::Differs => Some(alpha(p.error, 0.22)),
            Self::Change => Some(alpha(p.warning, 0.34)),
        }
    }
}

/// One tint per line of a pane: `right` is the diff's second text. The
/// selected difference stands out from the rest.
fn tints(diff: &Diff, lines: usize, right: bool, change: Option<usize>) -> Vec<Tint> {
    let mut out = vec![Tint::Plain; lines];
    for (n, hunk) in diff.hunks.iter().enumerate() {
        let range = if right { &hunk.right } else { &hunk.left };
        let tint = if Some(n) == change { Tint::Change } else { Tint::Differs };
        for line in range.clone().filter(|&line| line < lines) {
            out[line] = tint;
        }
    }
    out
}

/// Lines kept above a difference when stepping to it.
const HUNK_CONTEXT: usize = 3;

fn list_id() -> iced::widget::Id {
    iced::widget::Id::new("behind-list")
}

/// Scrolls `target` to the line beside the one at the top of `source`:
/// `source` is the diff's left side when `from_left`.
fn follow(rows: &[diff::Row], from_left: bool, source: &code_editor::Content, target: &mut code_editor::Content) {
    let Some(top) = source.scroll_top() else { return };
    if let Some(line) = counterpart(rows, from_left, clamp_top(top, source.line_count())) {
        target.scroll_to_line(line);
    }
}

/// The difference `by` steps from `from`, wrapping around; the first one
/// going forward and the last going back when none is selected.
fn step_change(from: Option<usize>, total: usize, by: isize) -> Option<usize> {
    if total == 0 {
        return None;
    }
    Some(match from {
        Some(at) => (at as isize + by).rem_euclid(total as isize) as usize,
        None if by < 0 => total - 1,
        None => 0,
    })
}

/// `merge` with the lines of its difference number `hunk` against `other`
/// replaced by `other`'s.
fn take_change(merge: &str, other: &str, hunk: usize) -> Option<String> {
    let d = diff::lines(merge, other, true);
    Some(diff::take(merge, other, d.hunks.get(hunk)?))
}

/// The inline scripts the mod's copy and the game's new version call that
/// differ between the two sides.
fn find_inline(data: &Data, b: &Behind, mod_text: &str, game_text: &str, game_dir: Option<&Path>) -> Vec<InlineScriptComparison> {
    let name = data.names.get(b.mod_position).map(String::as_str).unwrap_or_default();
    let mut left: Vec<(&str, &Path)> = Vec::new();
    let mut right: Vec<(&str, &Path)> = Vec::new();
    if let Some(Some(root)) = data.roots.get(b.mod_position) {
        left.push((name, root.as_path()));
    }
    if let Some(dir) = game_dir {
        left.push(("Vanilla", dir));
        right.push(("Vanilla", dir));
    }
    inline_scripts::find_comparisons(mod_text, &left, game_text, &right)
}

/// What the report for a mod's author is made of.
struct AuthorReport<'a> {
    mod_name: &'a str,
    category: &'a str,
    key: &'a str,
    mod_file: &'a str,
    base_file: &'a str,
    old_version: &'a str,
    new_version: &'a str,
    mod_text: &'a str,
    base_text: &'a str,
}

/// A message to paste into the mod's discussion page: what is out of date,
/// with the mod's copy and the game's new version.
fn author_report(r: &AuthorReport) -> String {
    let AuthorReport {
        mod_name,
        category,
        key,
        mod_file,
        base_file,
        old_version,
        new_version,
        mod_text,
        base_text,
    } = r;
    format!(
        "Hi! It looks like {mod_name} has an out-of-date override for Stellaris {new_version}:\n\n\
         • Object: `{key}`\n\
         • Category: `{category}`\n\
         • Mod file: `{mod_file}`\n\
         • Base game file: `{base_file}`\n\n\
         The mod's copy appears to be based on Stellaris {old_version} and is missing changes introduced in Stellaris {new_version}.\n\n\
         ```stellaris\n\
         # Current copy in {mod_name}\n\
         {mod_text}\n\
         ```\n\n\
         ```stellaris\n\
         # Base game version in Stellaris {new_version}\n\
         {base_text}\n\
         ```\n"
    )
}

/// The result on show in the review, with its job position and the mod's
/// copy that job started from.
fn review_item(batch: &Batch) -> Option<(&usize, &AiDone, &str)> {
    let (position, done) = batch.ready.get(batch.at)?;
    let mod_text = batch.plan.mod_texts.get(*position).map_or("", String::as_str);
    Some((position, done, mod_text))
}

/// Starts the batch's workers. Each result is streamed to the view as it
/// arrives; a cancelled run reports what finished and leaves the rest as
/// "not started".
fn run_batch(plan: Arc<BatchPlan>, id: u64, cancel: CancelToken) -> Task<Message> {
    let total = plan.jobs.len();
    let parallel = plan.parallel.min(total);
    let jobs = Arc::new(plan.jobs.clone());
    let provider = plan.provider.clone();
    let queue = Arc::new(Mutex::new(VecDeque::from((0..total).collect::<Vec<_>>())));
    let (tx, rx) = mpsc::channel::<BatchEvent>();
    for _ in 0..parallel {
        let (tx, queue, jobs, provider, cancel) = (tx.clone(), queue.clone(), jobs.clone(), provider.clone(), cancel.clone());
        std::thread::spawn(move || {
            loop {
                if cancel.is_cancelled() {
                    break;
                }
                let Some(position) = queue.lock().ok().and_then(|mut q| q.pop_front()) else {
                    break;
                };
                let result = jobs[position].run(&provider, Some(&cancel), &mut |_| {});
                if tx.send(BatchEvent::One(position, result)).is_err() {
                    break;
                }
            }
            let _ = tx.send(BatchEvent::WorkerDone);
        });
    }
    drop(tx);
    Task::stream(iced::stream::channel(
        32,
        async move |mut out: iced::futures::channel::mpsc::Sender<Message>| {
            let mut done = 0usize;
            let mut workers = 0usize;
            while workers < parallel {
                match rx.try_recv() {
                    Ok(BatchEvent::One(position, result)) => {
                        done += 1;
                        let _ = out.send(Message::BatchOne(id, position, result)).await;
                    }
                    Ok(BatchEvent::WorkerDone) => workers += 1,
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
                if workers < parallel {
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
            }
            let _ = out.send(Message::BatchFinished(id, done)).await;
        },
    ))
}

/// Reads the game's saved objects and compares them with the ones on disk.
fn build(analysis: &Analysis, game_dir: Option<PathBuf>, version: Option<String>) -> Data {
    let mut data = Data {
        revision: analysis.revision,
        names: analysis.names.clone(),
        ids: analysis.ids.clone(),
        roots: analysis.roots.clone(),
        ..Default::default()
    };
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
    let previous = Arc::new(previous);
    let (found, unreadable) = base_game::behind_counting_for_report(&previous, &current, &analysis.report, &analysis.roots);
    data.versions = Some((previous.version.clone(), version));
    data.now_hashes = found.iter().map(|b| b.now.as_ref().map(|s| patch::fingerprint(&s.text))).collect();
    data.behind = found;
    data.unreadable = unreadable;
    data.previous = Some(previous);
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

/// Saves one update, and its companion inline scripts, into the patch.
fn save_update(library: &mut Library, data: &Data, b: &Behind, now: &Saved, mod_text: &str, text: &str, scripts: &[MergedScript]) -> Result<String, String> {
    let script = merge_dialog::validate(&b.category, &b.key, text)?;
    for merged in scripts {
        let path =
            inline_scripts::file_path(&merged.name).ok_or_else(|| tf!("The updated inline script `{name}` has an unsafe path", name = merged.name.as_str()))?;
        library.save_file_merge(&path, merged.script.as_bytes(), merged.prints.clone())?;
    }
    let id = data.ids.get(b.mod_position).cloned().unwrap_or_default();
    let name = data.names.get(b.mod_position).cloned().unwrap_or_default();
    let existing = library.patch.as_ref().and_then(|p| p.get(&b.category, &b.key)).cloned();
    let prints = update_prints(existing.as_ref(), now, &id, &name, &b.file, mod_text);
    let message = library.save_merge(&b.category, &b.key, &script, prints)?;
    if !scripts.is_empty() {
        {
            let patch = library.patch.as_mut().ok_or_else(|| t!("The merged patch couldn't be opened"))?;
            patch
                .set_scripts(&b.category, &b.key, scripts.iter().map(|script| script.name.clone()).collect())
                .map_err(|e| tf!("Could not change the merged patch: {error}", error = e))?;
        }
        library.check_stale();
    }
    Ok(message)
}

/// The status line's summary of a finished batch.
fn batch_summary(batch: &Batch) -> String {
    let total = batch.plan.jobs.len() + batch.plan.unreadable.len();
    let mut line = tf!("Updated {saved} of {total}", saved = batch.saved, total = total);
    if batch.skipped > 0 {
        line.push_str(&tf!(" · {count} skipped", count = batch.skipped));
    }
    if !batch.failed.is_empty() {
        line.push_str(&tnf!(" · {count} failed", " · {count} failed", count = batch.failed.len()));
    }
    if !batch.not_started.is_empty() {
        line.push_str(&tnf!(" · {count} not started", " · {count} not started", count = batch.not_started.len()));
    }
    line
}

/// Thousands-separated token counts in the estimate sheet.
fn tokens(count: u64) -> String {
    let plain = count.to_string();
    let mut out = String::new();
    for (at, ch) in plain.chars().enumerate() {
        if at > 0 && (plain.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::Rgb;

    fn saved(text: &str) -> Saved {
        Saved {
            file: "common/x/a.txt".into(),
            text: text.into(),
        }
    }

    fn data() -> Data {
        Data {
            revision: 1,
            names: vec!["Mod".into()],
            ids: vec!["mod/a.mod".into()],
            roots: Vec::new(),
            behind: Vec::new(),
            now_hashes: Vec::new(),
            versions: Some(("v4.1".into(), "v4.2".into())),
            unreadable: 0,
            previous: None,
        }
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
            prints: vec![
                Print::new(VANILLA, "Vanilla", "common/x/a.txt", "old"),
                Print::new("mod/other.mod", "Other", "common/x/o.txt", "o"),
                Print::new("mod/here.mod", "Here", "common/x/h.txt", "h"),
            ],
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

    #[test]
    fn a_job_finds_the_vanilla_inline_script_the_mod_replaced() {
        let game = std::env::temp_dir().join(format!("dm-behind-game-{}", std::process::id()));
        let mod_dir = std::env::temp_dir().join(format!("dm-behind-mod-{}", std::process::id()));
        for dir in [&game, &mod_dir] {
            let _ = std::fs::remove_dir_all(dir);
            std::fs::create_dir_all(dir.join("common/inline_scripts")).unwrap();
        }
        std::fs::create_dir_all(mod_dir.join("common/inline_scripts/MECR")).unwrap();
        let old = "demand = { trigger = { always = yes } }";
        let now = "demand = { trigger = { is_ethic = ethic_militarist } }";
        std::fs::write(game.join("common/inline_scripts/imperialist.txt"), old).unwrap();
        std::fs::write(
            mod_dir.join("common/inline_scripts/MECR/imperialist.txt"),
            "demand = { trigger = { has_ethic = ethic_militarist } }",
        )
        .unwrap();
        let snapshots = std::env::temp_dir().join(format!("dm-behind-snapshots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&snapshots);
        let snapshot = Arc::new(base_game::ensure(&snapshots, &game, "v4.1").unwrap());
        // The game has since changed the vanilla script the mod replaced.
        std::fs::write(game.join("common/inline_scripts/imperialist.txt"), now).unwrap();
        let mut data = data();
        data.roots = vec![Some(mod_dir.clone())];
        data.previous = Some(snapshot.clone());
        let b = Behind {
            category: "common/pop_faction_types".into(),
            key: "imperialist".into(),
            mod_position: 0,
            file: "common/pop_faction_types/m.txt".into(),
            was: saved("imperialist = { inline_script = imperialist }"),
            now: Some(saved("imperialist = { inline_script = imperialist }")),
        };
        let mod_text = "imperialist = { inline_script = MECR/imperialist }";
        let job = Job::new(&data, &b, b.now.as_ref().unwrap(), mod_text, None, Some(game.clone()));
        let found = job.script_updates();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].name, "MECR/imperialist");
        assert_eq!(found[0].before.text, old);
        assert_eq!(found[0].after.text, now);
        assert_eq!(found[0].prints.len(), 2);
        // An unchanged vanilla script has nothing to bring forward.
        std::fs::write(game.join("common/inline_scripts/imperialist.txt"), old).unwrap();
        let data = Data {
            previous: Some(Arc::new(base_game::ensure(&snapshots, &game, "v4.1").unwrap())),
            ..data
        };
        let job = Job::new(&data, &b, b.now.as_ref().unwrap(), mod_text, None, Some(game.clone()));
        assert!(job.script_updates().is_empty());
        let _ = std::fs::remove_dir_all(&game);
        let _ = std::fs::remove_dir_all(&mod_dir);
        let _ = std::fs::remove_dir_all(&snapshots);
    }

    #[test]
    fn summary_counts_updated_failed_and_not_started() {
        let plan = BatchPlan {
            jobs: Vec::new(),
            indices: Vec::new(),
            mod_texts: Vec::new(),
            estimate: Estimate::default(),
            model: String::new(),
            parallel: 1,
            unreadable: Vec::new(),
            provider: Provider::claude("k"),
        };
        let batch = Batch {
            id: 0,
            plan: Arc::new(plan),
            phase: Phase::Summary,
            cancel: CancelToken::new(),
            results: Vec::new(),
            ready: Vec::new(),
            failed: vec![(0, "rejected".into()), (1, "unreadable".into())],
            not_started: vec![2],
            done: 2,
            at: 0,
            saved: 1,
            skipped: 0,
            price: None,
            stopping: false,
            problem: None,
            backed_up: false,
        };
        let line = batch_summary(&batch);
        assert!(line.contains("Updated 1 of 0"), "{line}");
        assert!(line.contains("2 failed"), "{line}");
        assert!(line.contains("1 not started"), "{line}");
    }

    #[test]
    fn token_counts_are_grouped() {
        assert_eq!(tokens(0), "0");
        assert_eq!(tokens(1234), "1,234");
        assert_eq!(tokens(1_234_567), "1,234,567");
    }

    #[test]
    fn overlay_is_shown_only_with_a_batch() {
        let p = Palette::default();
        let _: Rgb = p.accent;
        let state = State::new();
        assert!(state.overlay(&p).is_none());
        assert!(!state.has_sheet());
    }

    fn review_batch(results: usize) -> Batch {
        let plan = BatchPlan {
            jobs: Vec::new(),
            indices: Vec::new(),
            mod_texts: Vec::new(),
            estimate: Estimate::default(),
            model: String::new(),
            parallel: 1,
            unreadable: Vec::new(),
            provider: Provider::claude("k"),
        };
        let done = AiDone {
            script: "a = {}".into(),
            notes: String::new(),
            warnings: Vec::new(),
            scripts: Vec::new(),
            problem: None,
        };
        Batch {
            id: 7,
            plan: Arc::new(plan),
            phase: Phase::Review,
            cancel: CancelToken::new(),
            results: Vec::new(),
            ready: (0..results).map(|i| (i, done.clone())).collect(),
            failed: Vec::new(),
            not_started: Vec::new(),
            done: results,
            at: 0,
            saved: 0,
            skipped: 0,
            price: None,
            stopping: false,
            problem: None,
            backed_up: false,
        }
    }

    #[test]
    fn skipping_moves_on_without_saving_and_the_summary_counts_it() {
        let mut state = State::new();
        state.batch = Some(review_batch(2));

        assert_eq!(state.skip_batch(7), None, "another result is still to review");
        assert_eq!(state.batch.as_ref().unwrap().at, 1);

        let summary = state.skip_batch(7).expect("the last skip ends the review").0;
        assert!(summary.contains("Updated 0 of 0"), "{summary}");
        assert!(summary.contains("2 skipped"), "{summary}");
        assert_eq!(state.batch.as_ref().unwrap().phase, Phase::Summary);
    }

    #[test]
    fn the_review_shows_the_mod_copy_of_the_job_not_of_the_nth_result() {
        let mut batch = review_batch(0);
        let done = AiDone {
            script: "x".into(),
            notes: String::new(),
            warnings: Vec::new(),
            scripts: Vec::new(),
            problem: None,
        };
        batch.ready = vec![(2, done)];
        let mut plan = Arc::try_unwrap(batch.plan).ok().unwrap();
        plan.mod_texts = vec!["job0".into(), "job1".into(), "job2".into()];
        batch.plan = Arc::new(plan);

        let (position, _, mod_text) = review_item(&batch).unwrap();

        assert_eq!((*position, mod_text), (2, "job2"));
    }

    #[test]
    fn skipping_a_batch_that_is_not_in_review_does_nothing() {
        let mut state = State::new();
        let mut batch = review_batch(1);
        batch.phase = Phase::Running;
        state.batch = Some(batch);

        assert_eq!(state.skip_batch(7), None);
        assert_eq!(state.skip_batch(8), None);
        assert_eq!(state.batch.as_ref().unwrap().skipped, 0);
    }

    #[test]
    fn report_for_the_author_names_the_object_files_and_both_copies() {
        let report = author_report(&AuthorReport {
            mod_name: "Better Factions",
            category: "common/pop_faction_types",
            key: "imperialist",
            mod_file: "common/pop_faction_types/bf.txt",
            base_file: "common/pop_faction_types/00_pop_faction_types.txt",
            old_version: "4.1.5",
            new_version: "4.2.0",
            mod_text: "imperialist = { old = yes }",
            base_text: "imperialist = { new = yes }",
        });
        let expected = "Hi! It looks like Better Factions has an out-of-date override for Stellaris 4.2.0:\n\n\
             • Object: `imperialist`\n\
             • Category: `common/pop_faction_types`\n\
             • Mod file: `common/pop_faction_types/bf.txt`\n\
             • Base game file: `common/pop_faction_types/00_pop_faction_types.txt`\n\n\
             The mod's copy appears to be based on Stellaris 4.1.5 and is missing changes introduced in Stellaris 4.2.0.\n\n\
             ```stellaris\n\
             # Current copy in Better Factions\n\
             imperialist = { old = yes }\n\
             ```\n\n\
             ```stellaris\n\
             # Base game version in Stellaris 4.2.0\n\
             imperialist = { new = yes }\n\
             ```\n";
        assert_eq!(report, expected);
    }

    #[test]
    fn taking_a_change_copies_that_difference_from_the_mods_version() {
        let editor = "a\nb\nc\nd\ne\n";
        let mod_copy = "a\nB\nc\nd\nE\n";
        assert_eq!(take_change(editor, mod_copy, 0).as_deref(), Some("a\nB\nc\nd\ne\n"));
        assert_eq!(take_change(editor, mod_copy, 1).as_deref(), Some("a\nb\nc\nd\nE\n"));
        assert_eq!(take_change(editor, mod_copy, 2), None);
        assert_eq!(take_change(editor, editor, 0), None, "nothing to take when they agree");
    }

    #[test]
    fn stepping_through_differences_wraps_around() {
        assert_eq!(step_change(None, 3, 1), Some(0));
        assert_eq!(step_change(None, 3, -1), Some(2));
        assert_eq!(step_change(Some(2), 3, 1), Some(0));
        assert_eq!(step_change(Some(0), 3, -1), Some(2));
        assert_eq!(step_change(None, 0, 1), None);
    }

    #[test]
    fn differing_lines_are_tinted_and_the_selected_difference_stands_out() {
        let d = diff::lines("a\nb\nc\nd\ne\n", "a\nB\nc\nd\nE\n", true);
        assert_eq!(
            tints(&d, 5, false, Some(1)),
            vec![Tint::Plain, Tint::Differs, Tint::Plain, Tint::Plain, Tint::Change]
        );
        assert_eq!(
            tints(&d, 5, true, None),
            vec![Tint::Plain, Tint::Differs, Tint::Plain, Tint::Plain, Tint::Differs]
        );
    }

    fn numbered(from: usize, to: usize) -> String {
        (from..to).map(|n| format!("line {n}\n")).collect()
    }

    #[test]
    fn scrolling_the_editor_scrolls_the_mods_copy_to_the_lines_beside_it() {
        let copy = numbered(0, 300);
        let mut state = State::new();
        state.mod_text = Some(copy.clone());
        state.mod_pane = Some(code_editor::Content::with_text(&copy));
        state.set_editor(&format!("{}{copy}", numbered(1000, 1010)));

        state.act_on(Pane::Editor, text_editor::Action::Scroll { lines: 60 });

        let (editor, copy) = (
            state.editor.as_ref().unwrap().scroll_top().unwrap(),
            state.mod_pane.as_ref().unwrap().scroll_top().unwrap(),
        );
        assert!(editor > 55.0, "the editor moved: {editor}");
        assert!(
            (editor - 10.0 - copy).abs() <= 1.0,
            "the copy sits ten lines above, where the editor's extra lines end: {copy}"
        );
    }

    #[test]
    fn scrolling_a_game_version_scrolls_the_other_one_along() {
        let old = numbered(0, 300);
        let mut state = State::new();
        state.was_pane = Some(code_editor::Content::with_text(&old));
        state.now_pane = Some(code_editor::Content::with_text(&old));
        state.game_diff = diff::lines(&old, &old, true);

        state.act_on(Pane::Now, text_editor::Action::Scroll { lines: 90 });

        let (now, was) = (
            state.now_pane.as_ref().unwrap().scroll_top().unwrap(),
            state.was_pane.as_ref().unwrap().scroll_top().unwrap(),
        );
        assert!(now > 80.0 && (now - was).abs() <= 1.0, "now {now}, was {was}");
    }

    #[test]
    fn replacing_the_editor_text_keeps_the_view_where_it_was() {
        let text = numbered(0, 300);
        let mut state = State::new();
        state.set_editor(&text);
        state.editor.as_mut().unwrap().scroll_to_line(100);

        state.set_editor(&numbered(0, 300).replace("line 5\n", "five\n"));

        assert!((state.editor.as_ref().unwrap().scroll_top().unwrap() - 100.0).abs() <= 1.0);
    }

    fn library_without_disk() -> Library {
        Library {
            user_dir: PathBuf::from("user"),
            backup_dir: PathBuf::from("backups"),
            collections_path: std::env::temp_dir().join(format!("drukhal-test-collections-{}.json", std::process::id())),
            settings_path: std::env::temp_dir().join(format!("drukhal-test-settings-{}.json", std::process::id())),
            game: None,
            settings: drukhal_core::settings::Settings::default(),
            collections: drukhal_core::mods::collections::Collections::starting_with(Vec::new()),
            state: drukhal_core::load_order_state::State::new(Vec::new()),
            error: None,
            issues: HashMap::new(),
            workshop_signals: HashMap::new(),
            patch: None,
            stale: Vec::new(),
            analysis: None,
            last_session: None,
            saves: 0,
            moving_patch: false,
        }
    }

    fn two_objects() -> State {
        let object = |key: &str| Behind {
            category: "common/x".into(),
            key: key.into(),
            mod_position: 0,
            file: "common/x/a.txt".into(),
            was: saved("a"),
            now: Some(saved("b")),
        };
        let mut state = State::new();
        state.data = Some(Arc::new(Data {
            behind: vec![object("one"), object("two")],
            ..data()
        }));
        state
    }

    #[test]
    fn the_list_stays_on_the_object_being_updated_while_the_ai_runs() {
        let mut library = library_without_disk();
        let mut state = two_objects();
        state.busy = true;

        let _ = state.update(&mut library, Message::Step(1));
        let _ = state.update(&mut library, Message::Select(1));

        assert_eq!(state.selected, 0);
    }

    #[test]
    fn the_hidden_editor_is_not_linted_saved_or_updated_while_game_changes_show() {
        let mut library = library_without_disk();
        let mut state = two_objects();
        state.set_editor("a = { b = { }");
        state.show_game_changes = true;

        let (_, lint) = state.update(&mut library, Message::MenuLint);
        let (_, save) = state.update(&mut library, Message::Save);
        let _ = state.update(&mut library, Message::UpdateAi);

        assert!(lint.is_none() && save.is_none());
        assert_eq!(state.editor.as_ref().unwrap().text(), "a = { b = { }");
        assert!(!state.busy);
    }

    #[test]
    fn the_inline_sheet_saves_the_shown_script_to_the_patch() {
        let root = std::env::temp_dir().join(format!("drukhal-behind-inline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("user").join("mod")).unwrap();
        let mut library = library_without_disk();
        library.user_dir = root.join("user");
        library.backup_dir = root.join("backups");
        let (target, _) = library.collections.patch_target(false, |_| false);
        library.patch = Some(drukhal_core::merge::patch::Patch::open(&library.user_dir, &target).unwrap());
        let file = |name: &str, label: &str, text: &str| inline_scripts::InlineScriptFile {
            name: name.into(),
            path: format!("common/inline_scripts/{name}.txt"),
            source_label: label.into(),
            text: text.into(),
        };
        let mut state = State::new();
        state.inline = vec![InlineScriptComparison {
            left: file("MECR/cost", "Vanilla", "cost = 1\n"),
            right: file("MECR/cost", "Mod", "cost = 2\n"),
            replaces_stat_block: false,
            params: Vec::new(),
        }];

        let _ = state.update(&mut library, Message::OpenInline);
        let (_, notice) = state.update(&mut library, Message::InlineSave);

        assert!(matches!(notice, Some((_, false))), "saved without an error: {notice:?}");
        assert_eq!(
            library.patch.as_ref().unwrap().read_file("common/inline_scripts/MECR/cost.txt").unwrap(),
            "cost = 2\n"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn alt_chords_follow_the_gtk_update_view() {
        use keyboard::key::Named;
        let alt = keyboard::Modifiers::ALT;
        let ch = |s| keyboard::Key::Character(s);
        assert!(matches!(chord(keyboard::Key::Named(Named::PageDown), alt), Some(Message::Step(1))));
        assert!(matches!(chord(keyboard::Key::Named(Named::PageUp), alt), Some(Message::Step(-1))));
        assert!(matches!(chord(ch("t"), alt), Some(Message::TakeChange)));
        assert!(matches!(chord(ch("c"), alt), Some(Message::TakeChange)));
        assert!(matches!(chord(ch("m"), alt), Some(Message::UpdateAi)));
        assert!(matches!(chord(ch("e"), alt), Some(Message::MergeTool)));
        assert!(matches!(chord(ch("s"), alt), Some(Message::Save)));
        assert!(matches!(chord(ch("]"), alt), Some(Message::StepChange(1))));
        assert!(matches!(chord(keyboard::Key::Named(Named::ArrowUp), alt), Some(Message::StepChange(-1))));
        assert!(chord(ch("s"), keyboard::Modifiers::empty()).is_none(), "typing an s stays typing");
        assert!(chord(ch("q"), alt).is_none());
        assert!(matches!(chord(ch("s"), keyboard::Modifiers::CTRL), Some(Message::Save)));
        assert!(matches!(
            chord(ch("f"), keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT),
            Some(Message::MenuLint)
        ));
    }

    #[test]
    fn replacing_the_editor_text_recomputes_the_differences_and_drops_the_selection() {
        let mut state = State::new();
        state.mod_text = Some("a\nB\nc\n".into());
        state.set_editor("a\nb\nc\n");
        assert_eq!(state.diff.hunks.len(), 1);
        state.change = step_change(state.change, state.diff.hunks.len(), 1);
        assert_eq!(state.change, Some(0));

        state.set_editor("a\nB\nc\n");

        assert!(state.diff.hunks.is_empty());
        assert_eq!(state.change, None);
    }

    #[test]
    fn inline_hunk_action_copies_mod_change_into_editor() {
        let mut library = library_without_disk();
        let mut state = State::new();
        let mod_text = "a\nB\nc\nD\n";
        state.mod_text = Some(mod_text.into());
        state.mod_pane = Some(code_editor::Content::with_text(mod_text));
        state.set_editor("a\nb\nc\nd\n");
        assert_eq!(state.diff.hunks.len(), 2);

        let _ = state.update(&mut library, Message::InlineHunkAction(1));

        assert_eq!(state.editor.as_ref().unwrap().text(), "a\nB\nc\nd\n");
        assert_eq!(state.diff.hunks.len(), 1);
    }

    #[test]
    fn ai_stream_ignores_stale_runs_and_buffers_current() {
        let mut library = library_without_disk();
        let mut state = State::new();
        state.ai_run = 3;

        let _ = state.update(&mut library, Message::AiStream(0, 2, ai::Progress::Thinking("old".into())));
        assert!(state.ai_thinking.is_empty());

        let _ = state.update(&mut library, Message::AiStream(0, 3, ai::Progress::Thinking("merging".into())));
        assert_eq!(state.ai_thinking.latest(), "merging");
    }

    #[test]
    fn summary_excludes_merged_and_removed_objects() {
        let mut library = library_without_disk();
        let user_dir = std::env::temp_dir().join(format!("drukhal-behind-summary-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&user_dir);
        let target = drukhal_core::merge::patch::Target::new("test_patch", "Test");
        let mut patch = drukhal_core::merge::patch::Patch::open(&user_dir, &target).unwrap();
        patch
            .save(&user_dir, None, "common/buildings", "b_done", "b_done = { cost = 2 }\n", Vec::new())
            .unwrap();
        library.patch = Some(patch);

        let item = |key: &str, now: Option<&str>| drukhal_core::merge::base_game::Behind {
            category: "common/buildings".into(),
            key: key.into(),
            mod_position: 0,
            file: "common/buildings/b.txt".into(),
            was: drukhal_core::merge::base_game::Saved {
                file: "common/buildings/b.txt".into(),
                text: format!("{key} = {{ cost = 1 }}"),
            },
            now: now.map(|t| drukhal_core::merge::base_game::Saved {
                file: "common/buildings/b.txt".into(),
                text: t.into(),
            }),
        };

        let mut state = State::new();
        state.data = Some(Arc::new(Data {
            revision: 1,
            versions: Some(("4.0".into(), "4.1".into())),
            behind: vec![
                item("b_done", Some("b_done = { cost = 2 }")),
                item("b_open", Some("b_open = { cost = 2 }")),
                item("b_removed", None),
            ],
            names: vec!["Mod".into()],
            ids: vec!["mod/a.mod".into()],
            roots: vec![None],
            previous: None,
            unreadable: 0,
            now_hashes: Vec::new(),
        }));

        assert_eq!(state.summary(&library), Some((Some(("4.0".into(), "4.1".into())), 1)));

        library
            .patch
            .as_mut()
            .unwrap()
            .save(&user_dir, None, "common/buildings", "b_open", "b_open = { cost = 2 }\n", Vec::new())
            .unwrap();
        assert_eq!(state.summary(&library), Some((Some(("4.0".into(), "4.1".into())), 0)));

        let _ = std::fs::remove_dir_all(&user_dir);
    }

    #[test]
    fn keep_as_is_acknowledges_without_patch_and_reopens_on_vanilla_change() {
        let mut library = library_without_disk();
        let make_state = |now_text: &str, mod_id: &str| {
            let b = Behind {
                category: "common/buildings".into(),
                key: "b_keep".into(),
                mod_position: 0,
                file: "common/buildings/b.txt".into(),
                was: saved("b_keep = { cost = 1 }"),
                now: Some(saved(now_text)),
            };
            let now_hash = patch::fingerprint(now_text);
            let mut state = State::new();
            state.data = Some(Arc::new(Data {
                revision: 1,
                versions: Some(("4.1".into(), "4.2".into())),
                behind: vec![b],
                now_hashes: vec![Some(now_hash)],
                names: vec!["Mod".into()],
                ids: vec![mod_id.into()],
                roots: vec![None],
                previous: None,
                unreadable: 0,
            }));
            state.mod_text = Some("b_keep = { cost = 9 }".into());
            state.set_editor("b_keep = { cost = 9 }");
            state
        };

        let mut state = make_state("b_keep = { cost = 2 }", "mod/a.mod");
        assert_eq!(state.summary(&library), Some((Some(("4.1".into(), "4.2".into())), 1)));

        let (_, notice) = state.update(&mut library, Message::KeepAsIs);
        assert!(matches!(notice, Some((_, false))));
        assert!(library.patch.is_none());
        assert!(!library.merged("common/buildings", "b_keep"));
        assert!(library.settings.ignored.contains(&ack_key("common/buildings", "b_keep")));
        assert_eq!(state.summary(&library), Some((Some(("4.1".into(), "4.2".into())), 0)));

        // Re-opens when vanilla changes again.
        let changed_vanilla = make_state("b_keep = { cost = 3 }", "mod/a.mod");
        assert_eq!(changed_vanilla.summary(&library), Some((Some(("4.1".into(), "4.2".into())), 1)));

        // Re-opens when a different mod wins the object.
        let changed_winner = make_state("b_keep = { cost = 2 }", "mod/other.mod");
        assert_eq!(changed_winner.summary(&library), Some((Some(("4.1".into(), "4.2".into())), 1)));

        let _ = std::fs::remove_file(&library.settings_path);
    }

    #[test]
    fn saving_merge_clears_behind_acknowledgment() {
        let mut library = library_without_disk();
        let user_dir = std::env::temp_dir().join(format!("drukhal-behind-clear-ack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&user_dir);
        library.user_dir = user_dir.clone();
        library.backup_dir = user_dir.join("backups");
        let key = ack_key("common/buildings", "b_keep");
        let prints = vec![
            Print::new(VANILLA, "Vanilla", "common/buildings/b.txt", "b_keep = { cost = 2 }"),
            Print::new("mod/a.mod", "Mod", "common/buildings/b.txt", "b_keep = { cost = 9 }"),
        ];
        library.ignore_with_prints(key.clone(), prints).unwrap();
        assert!(library.settings.ignored.contains(&key));
        assert!(library.settings.ignored_prints.contains_key(&key));

        library.save_merge("common/buildings", "b_keep", "b_keep = { cost = 10 }", Vec::new()).unwrap();
        assert!(!library.settings.ignored.contains(&key));
        assert!(!library.settings.ignored_prints.contains_key(&key));

        let _ = std::fs::remove_dir_all(&user_dir);
        let _ = std::fs::remove_file(&library.settings_path);
    }
}
