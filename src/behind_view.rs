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

use drukhal_core::merge::ai::{self, CancelToken, Estimate, MergedScript, Price, Provider, Versions};
use drukhal_core::merge::base_game::{self, Behind, Saved, Snapshot};
use drukhal_core::merge::inline_scripts;
use drukhal_core::merge::patch::{Merge, Print, VANILLA};
use drukhal_core::merge::scan::Analysis;
use drukhal_core::merge::source::{self, Source};
use drukhal_core::merge::snapshot;
use drukhal_core::merge::update_all;
use drukhal_core::merge::{validate, vocabulary};
use drukhal_core::{diagnostics, merge_dialog};
use iced::futures::SinkExt;
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, text_editor};
use iced::{Background, Border, Color, Element, Fill, Length, Task};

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
    /// The game's objects before the update, for the inline scripts a mod
    /// replaced and the game has since changed.
    pub previous: Option<Arc<Snapshot>>,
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
    fn new(
        data: &Data,
        b: &Behind,
        now: &Saved,
        mod_text: &str,
        existing: Option<&str>,
        game_dir: Option<PathBuf>,
    ) -> Self {
        let label = data.names.get(b.mod_position).cloned().unwrap_or_default();
        let copy = |text: &str| Source { label: label.clone(), file: b.file.clone(), text: text.to_owned() };
        let (old, new) = data.versions.clone().unwrap_or_default();
        Self {
            category: b.category.clone(),
            key: b.key.clone(),
            before: Source { label: tf!("Stellaris {version}", version = old.as_str()), file: b.was.file.clone(), text: b.was.text.clone() },
            after: Source { label: tf!("Stellaris {version}", version = new.as_str()), file: now.file.clone(), text: now.text.clone() },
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
        Versions { before: &self.before, after: &self.after, mod_copy: &self.mod_copy }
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
            let Some(new) = inline_scripts::read_inline_script(&game_roots, &old_name) else { continue };
            if old.text.trim() == new.text.trim() {
                continue;
            }
            let Some(mod_file) = inline_scripts::read_inline_script(&mod_roots, &mod_name) else { continue };
            let Some(path) = inline_scripts::file_path(&mod_name) else { continue };
            found.push(ScriptUpdate {
                name: mod_name,
                path,
                before: Source { label: previous.version.clone(), file: old.file.clone(), text: old.text.clone() },
                after: Source { label: self.version.clone(), file: new.path.clone(), text: new.text.clone() },
                mod_copy: Source { label: self.mod_copy.label.clone(), file: mod_file.path.clone(), text: mod_file.text.clone() },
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
    fn companion_scripts(
        &self,
        provider: &Provider,
        cancel: Option<&CancelToken>,
        on: &mut dyn FnMut(ai::Progress),
    ) -> Result<Vec<MergedScript>, String> {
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
            let versions = Versions { before: &script.before, after: &script.after, mod_copy: &script.mod_copy };
            let checked = ai::update_file_checked(provider, "common/inline_scripts", &script.name, &versions, &check, on)?;
            let text = checked.script.map_err(|problem| tf!("The replaced inline script `{name}` was rejected: {problem}", name = script.name.as_str(), problem = problem.as_str()))?;
            updated.push(MergedScript { name: script.name, script: text, prints: script.prints });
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
            .chain([self.before.text.as_str(), self.after.text.as_str(), self.mod_copy.text.as_str(), self.mod_text.text.as_str()])
            .collect();
        let warnings = vocabulary::unknown(&script, known);
        Ok(AiDone { script, notes: checked.merged.notes, warnings, scripts, problem })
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
        f.debug_struct("BatchPlan").field("objects", &self.jobs.len()).field("parallel", &self.parallel).finish()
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
    kept: usize,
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
    editor: Option<text_editor::Content>,
    notes: String,
    warnings: Vec<String>,
    error: Option<String>,
    busy: bool,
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
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Arc<Data>),
    Select(usize),
    UpdateAi,
    AiDone(usize, Result<AiDone, String>),
    StopAi,
    /// Save a result validation rejected, after the player asks for it.
    UseAnyway,
    UseModVersion,
    UseGameVersion,
    EditorAction(text_editor::Action),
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
    BatchKeep(u64),
}

pub type Notice = Option<(String, bool)>;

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
            notes: String::new(),
            warnings: Vec::new(),
            error: None,
            busy: false,
            scripts: Vec::new(),
            cancel: None,
            stopping: false,
            problem: None,
            confirmed: false,
            show_game_changes: false,
            preparing: false,
            batch: None,
            batch_id: 0,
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
        self.editor = None;
        self.notes.clear();
        self.warnings.clear();
        self.error = None;
        self.busy = false;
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
    }

    /// Whether a sheet of this tool is over the page.
    pub fn has_sheet(&self) -> bool {
        self.batch.is_some()
    }

    /// Closes a sheet left open over the page, stopping a run in progress.
    pub fn close_sheet(&mut self) {
        if let Some(batch) = &self.batch {
            batch.cancel.cancel();
        }
        self.batch = None;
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
                                self.editor = Some(text_editor::Content::with_text(&done.script));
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
            Message::UseAnyway => {
                if self.problem.is_some() {
                    self.confirmed = true;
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
                    kept: 0,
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
                    self.batch
                        .as_ref()
                        .filter(|b| b.id == id && b.phase == Phase::Review)
                        .and_then(|b| {
                            let (position, done) = b.ready.get(b.at)?;
                            Some((b.plan.indices.get(*position).copied()?, b.plan.mod_texts.get(*position).cloned()?, done.clone()))
                        }),
                ) else {
                    return (Task::none(), None);
                };
                let (index, mod_text, done) = info;
                let Some(b) = data.behind.get(index).cloned() else { return (Task::none(), None) };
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
            Message::BatchKeep(id) => {
                let advance = self.batch.as_ref().filter(|b| b.id == id && b.phase == Phase::Review).is_some();
                if advance {
                    if let Some(batch) = self.batch.as_mut().filter(|b| b.id == id) {
                        batch.kept += 1;
                        batch.problem = None;
                    }
                    notice = self.advance_batch();
                }
                Task::none()
            }
        };
        (task, notice)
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
        self.mod_text = None;
        self.editor = None;
        self.notes.clear();
        self.warnings.clear();
        self.error = None;
        self.scripts.clear();
        self.problem = None;
        self.confirmed = false;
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
        let existing = library.patch.as_ref().and_then(|p| p.get(&b.category, &b.key)).map(|m| m.script.clone());
        let job = Job::new(data, b, &now, &mod_text, existing.as_deref(), library.game_dir());
        let index = self.selected;
        let settings = library.settings.clone();
        let cancel = CancelToken::new();
        let job_cancel = cancel.clone();
        self.busy = true;
        self.error = None;
        self.cancel = Some(cancel);
        self.stopping = false;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let settings = settings.with_keyring().settings;
                    let provider = settings.ready_provider().ok_or_else(|| t!("Set up an AI provider in the settings first"))?;
                    ai::set_instructions(&settings.ai_instructions);
                    job.run(&provider, Some(&job_cancel), &mut |_| {})
                })
                .await
                .unwrap_or_else(|_| Err(t!("The update failed")))
            },
            move |result| Message::AiDone(index, result),
        )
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
        let chosen = update_all::included(&data.behind, |category, key| library.merged(category, key));
        if chosen.is_empty() {
            return (Task::none(), Some((t!("Every changed object is already in the patch"), false)));
        }
        let existing: HashMap<(String, String), String> = chosen
            .iter()
            .filter_map(|&i| {
                let b = &data.behind[i];
                library.patch.as_ref().and_then(|p| p.get(&b.category, &b.key)).map(|m| ((b.category.clone(), b.key.clone()), m.script.clone()))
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
                    Arc::new(BatchPlan { jobs, indices, mod_texts, estimate, model, parallel, unreadable, provider })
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
            if self.problem.is_some() && !self.confirmed {
                return Some((t!("This result failed validation. Use It Anyway to save it, or fix it by hand."), true));
            }
            let editor = self.editor.as_ref()?;
            editor.text()
        };
        let name = data.names.get(position).cloned().unwrap_or_default();
        let id = data.ids.get(position).cloned().unwrap_or_default();
        let scripts = if keep { &[][..] } else { &self.scripts[..] };
        let data = self.data.clone()?;
        let b = data.behind.get(self.selected)?;
        match save_update(library, &data, b, &now, &mod_text, &text, scripts) {
            Ok(message) => {
                self.error = None;
                let _ = (category, key, file, name, id);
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
            let saved = library.merged(&b.category, &b.key);
            let status: Element<'a, Message> = match (&b.now, saved) {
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
        let left = data.behind.iter().any(|b| b.now.is_some() && !library.merged(&b.category, &b.key));
        let all = row![
            button(row![icon(icons::AI, 18, p.on_accent), text(t!("Update All with AI")).size(14).color(c(p.on_accent))].spacing(8).align_y(iced::Center))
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
                row![text(tnf!("{count} object", "{count} objects", count = data.behind.len())).size(20), space().width(Fill), text(versions).font(MONO).size(11).color(c(p.muted))].align_y(iced::Center),
                text(t!("These mods still load their own copy of an object the base game changed.")).size(12).color(c(p.muted)),
                all,
                note,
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
        if !self.scripts.is_empty() {
            notes = notes.push(note(p, tnf!("{count} inline script updated with this object", "{count} inline scripts updated with this object", count = self.scripts.len()), p.success));
        }
        if !self.warnings.is_empty() {
            notes = notes.push(note(p, tf!("Not found in Stellaris {version} or the mod's copy: {keys}. Check these before saving.", version = new_version.as_str(), keys = self.warnings.join(", ")), p.warning));
        }
        if let Some(problem) = &self.problem {
            let message = if self.confirmed {
                tf!("You chose to use a result that failed validation: {problem}. Check it before saving.", problem = problem.as_str())
            } else {
                tf!("The model's result failed validation: {problem}. It is shown as a draft only. Fix it by hand, use it anyway, or discard it.", problem = problem.as_str())
            };
            notes = notes.push(note(p, message, p.error));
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
        let can_save = has_mod && self.editor.is_some() && (self.problem.is_none() || self.confirmed);
        let mut actions = row![
            button(row![icon(icons::AI, 18, p.on_accent), text(if self.busy { if self.stopping { t!("Stopping…") } else { t!("Updating…") } } else { t!("Update with AI") }).size(14).color(c(p.on_accent))].spacing(8).align_y(iced::Center))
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
            actions = actions.push(button(text(t!("Use It Anyway")).size(13)).padding([10, 16]).on_press(Message::UseAnyway).style(move |_, s| pill(p.warning, p.on_window, s)));
        }
        actions = actions
            .push(button(text(t!("Save to Merged Patch")).size(13))
                .padding([10, 16])
                .on_press_maybe(can_save.then_some(Message::Save))
                .style(move |_, s| pill(p.container_high, p.on_window, s)))
            .push(space().width(Fill))
            .push(button(text(t!("Use Mod's Version")).size(12))
                .padding([8, 12])
                .on_press_maybe(has_mod.then_some(Message::UseModVersion))
                .style(move |_, s| ghost(p.on_window, s)))
            .push(button(text(t!("Use Game's Version")).size(12))
                .padding([8, 12])
                .on_press_maybe(has_mod.then_some(Message::UseGameVersion))
                .style(move |_, s| ghost(p.on_window, s)))
            .push(button(text(if self.show_game_changes { t!("Compare with the mod's copy") } else { t!("Game Changes") }).size(12))
                .padding([8, 12])
                .on_press(Message::ToggleGameChanges)
                .style(move |_, s| ghost(p.on_window, s)));
        let actions = actions.spacing(8).align_y(iced::Center);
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

    /// The estimate, the run, each result and the summary, over the page.
    pub fn overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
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
                    body = body.push(note(p, tnf!("{count} object can't be read and will be skipped", "{count} objects can't be read and will be skipped", count = batch.plan.unreadable.len()), p.warning));
                }
                (
                    tnf!("Update {count} Object with AI?", "Update {count} Objects with AI?", count = batch.plan.jobs.len()),
                    body.into(),
                    row![
                        button(text(t!("Cancel")).size(14)).padding([10, 18]).on_press(Message::BatchClose(id)).style(move |_, s| ghost(p.on_window, s)),
                        button(text(t!("Update All")).size(14)).padding([10, 18]).on_press(Message::BatchConfirm(id)).style(move |_, s| pill(p.accent, p.on_accent, s)),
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
                    row![container(space()).width(width).height(8).style(move |_| surface(p.success, p.success, 4.0)), container(space()).width(Fill).height(8).style(move |_| surface(p.container_high, p.container_high, 4.0))].spacing(2),
                    text(tf!("{done} of {total} done", done = done, total = total)).size(13).color(c(p.muted)),
                    note(p, t!("You can stop the run; the results already in will still be shown for review."), p.muted),
                ]
                .spacing(12);
                (
                    t!("Update All with AI"),
                    body.into(),
                    row![button(text(if batch.stopping { t!("Stopping…") } else { t!("Stop") }).size(14)).padding([10, 18]).on_press_maybe((!batch.stopping).then_some(Message::BatchStop(id))).style(move |_, s| pill(p.container_high, p.on_window, s))].into(),
                )
            }
            Phase::Review => {
                let (position, done) = batch.ready.get(batch.at)?;
                let index = batch.plan.indices.get(*position).copied().unwrap_or_default();
                let data = self.data.as_deref();
                let b = data.and_then(|d| d.behind.get(index));
                let mod_name = b.and_then(|b| data?.names.get(b.mod_position).cloned()).unwrap_or_default();
                let mod_text = batch.plan.mod_texts.get(batch.at).map(String::as_str).unwrap_or_default();
                let (left_title, left_file) = b.map(|b| (mod_name, b.file.clone())).unwrap_or_else(|| (t!("Mod"), String::new()));
                let right_file = b.and_then(|b| b.now.as_ref()).map(|now| now.file.clone()).unwrap_or_default();
                let mut notes = column![note(p, tf!("Notes from the model: {notes}", notes = done.notes.trim()), p.success)].spacing(6);
                if !done.scripts.is_empty() {
                    notes = notes.push(note(p, tnf!("{count} inline script updated with this object", "{count} inline scripts updated with this object", count = done.scripts.len()), p.success));
                }
                if !done.warnings.is_empty() {
                    notes = notes.push(note(p, tf!("Not found in Stellaris {version} or the mod's copy: {keys}. Check these before saving.", version = batch.plan.jobs[*position].version.as_str(), keys = done.warnings.join(", ")), p.warning));
                }
                if let Some(problem) = &batch.problem {
                    notes = notes.push(note(p, problem.clone(), p.error));
                }
                let body = column![
                    text(tnf!("{n} of {total} objects to review", "{n} of {total} objects to review", n = batch.at + 1, total = batch.ready.len())).size(12).color(c(p.muted)),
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
                        button(text(t!("Close")).size(14)).padding([10, 18]).on_press(Message::BatchClose(id)).style(move |_, s| ghost(p.on_window, s)),
                        button(text(t!("Keep as is (the mod's version)")).size(14)).padding([10, 18]).on_press(Message::BatchKeep(id)).style(move |_, s| pill(p.container_high, p.on_window, s)),
                        button(text(t!("Save to Merged Patch")).size(14)).padding([10, 18]).on_press(Message::BatchSave(id)).style(move |_, s| pill(p.accent, p.on_accent, s)),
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
                    row![button(text(t!("Done")).size(14)).padding([10, 18]).on_press(Message::BatchClose(id)).style(move |_, s| pill(p.accent, p.on_accent, s))].into(),
                )
            }
        };
        let card = container(
            column![
                text(title).size(22),
                container(body).height(Fill),
                row![space().width(Fill), buttons].spacing(8),
            ]
            .spacing(14),
        )
        .padding(22)
        .width(800)
        .height(620)
        .style(move |_| surface(p.container_high, p.on_window, 24.0));
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style { background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))), ..Default::default() })).on_press(Message::BatchClose(id));
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }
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
                let Some(position) = queue.lock().ok().and_then(|mut q| q.pop_front()) else { break };
                let result = jobs[position].run(&provider, Some(&cancel), &mut |_| {});
                if tx.send(BatchEvent::One(position, result)).is_err() {
                    break;
                }
            }
            let _ = tx.send(BatchEvent::WorkerDone);
        });
    }
    drop(tx);
    Task::stream(iced::stream::channel(32, async move |mut out: iced::futures::channel::mpsc::Sender<Message>| {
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
    }))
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
    let previous = Arc::new(previous);
    let (found, unreadable) = base_game::behind_counting(&previous, &current, &analysis.report.defined, &analysis.roots);
    data.versions = Some((previous.version.clone(), version));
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
fn save_update(
    library: &mut Library,
    data: &Data,
    b: &Behind,
    now: &Saved,
    mod_text: &str,
    text: &str,
    scripts: &[MergedScript],
) -> Result<String, String> {
    let script = merge_dialog::validate(&b.category, &b.key, text)?;
    for merged in scripts {
        let path = inline_scripts::file_path(&merged.name).ok_or_else(|| tf!("The updated inline script `{name}` has an unsafe path", name = merged.name.as_str()))?;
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
    if batch.kept > 0 {
        line.push_str(&tnf!(" · {count} object kept as is", " · {count} objects kept as is", count = batch.kept));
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
        Saved { file: "common/x/a.txt".into(), text: text.into() }
    }

    fn data() -> Data {
        Data {
            revision: 1,
            names: vec!["Mod".into()],
            ids: vec!["mod/a.mod".into()],
            roots: Vec::new(),
            behind: Vec::new(),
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
        std::fs::write(mod_dir.join("common/inline_scripts/MECR/imperialist.txt"), "demand = { trigger = { has_ethic = ethic_militarist } }").unwrap();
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
        let data = Data { previous: Some(Arc::new(base_game::ensure(&snapshots, &game, "v4.1").unwrap())), ..data };
        let job = Job::new(&data, &b, b.now.as_ref().unwrap(), mod_text, None, Some(game.clone()));
        assert!(job.script_updates().is_empty());
        let _ = std::fs::remove_dir_all(&game);
        let _ = std::fs::remove_dir_all(&mod_dir);
        let _ = std::fs::remove_dir_all(&snapshots);
    }

    #[test]
    fn summary_counts_updated_kept_and_failed() {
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
            kept: 1,
            price: None,
            stopping: false,
            problem: None,
            backed_up: false,
        };
        let line = batch_summary(&batch);
        assert!(line.contains("Updated 1 of 0"), "{line}");
        assert!(line.contains("1 object kept as is"), "{line}");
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
}
