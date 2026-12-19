//! Merging every conflict in one folder with AI: shows how many calls it
//! takes and roughly what they cost, then merges the ticked ones, several at
//! once if the settings say so, saving each to the merged patch as soon as
//! it's done, and reports the tokens and money actually used. A result the
//! checks reject goes back to the model once for a correction. Stop lets the
//! merges in progress finish and starts no more.
//!
//! A folder of overridden files works the same way: each file is planned
//! object by object, its conflicting objects are merged one AI call each,
//! and the combined file is saved. The patch is backed up before the run's
//! first save, so a run that saves nothing leaves no backup behind.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use drukhal_core::merge::ai::{self, CancelToken, Checked, Estimate, MergeContext, Price, Progress, Provider, Usage};
use drukhal_core::merge::conflicts::{self, Reason};
use drukhal_core::merge::file_merge::{self, Plan, StagedScripts, Status as Piece};
use drukhal_core::merge::inline_scripts::{self, ScriptRoot};
use drukhal_core::merge::patch::{FileMerge, Merge, Patch, Print};
use drukhal_core::merge::scan::Analysis;
use drukhal_core::merge::snapshot;
use drukhal_core::merge::source::{self, Source};
use drukhal_core::merge::trivial::{self, Resolved};
use drukhal_core::merge_dialog;
use drukhal_core::settings::Settings;
use iced::widget::{button, checkbox, column, container, progress_bar, row, scrollable, space, text, tooltip};
use iced::{Element, Fill, Task};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, c, ghost, icon, icons, pill, surface};
use crate::tool_ui::banner;

/// One conflict of the folder, as an index into the scan's report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Object(usize),
    File(usize),
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(u64, Box<Ready>),
    Price(u64, Option<Price>),
    Toggle(usize),
    SelectAll(bool),
    Start,
    Stop,
    Stream(u64, usize, Progress),
    Done(u64, usize, Box<Finished>),
    /// Show or hide the merged result of row `i`.
    Show(usize),
    /// Close the sheet; a run in progress keeps going, hidden.
    Close,
    /// Show the sheet of a run that was hidden.
    Reopen,
}

/// What the host has to do after an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Drop the state: the run is over and the sheet closed.
    Closed,
    /// The sheet was closed but its run goes on; keep the state.
    Hidden,
    /// Drop the state and open the AI settings: a merge needs a provider.
    SetUpAi,
    Notice(String, bool),
}

static RUNS: AtomicU64 = AtomicU64::new(0);

/// A run number no earlier run, of this or a closed [`State`], ever had.
fn next_run() -> u64 {
    RUNS.fetch_add(1, Ordering::Relaxed) + 1
}

/// Which conflicts Merge All takes from a folder's picks: the objects when
/// there are any, else the files.
pub fn select(picks: &[Pick]) -> Vec<Pick> {
    let objects: Vec<Pick> = picks.iter().copied().filter(|p| matches!(p, Pick::Object(_))).collect();
    if objects.is_empty() {
        picks.iter().copied().filter(|p| matches!(p, Pick::File(_))).collect()
    } else {
        objects
    }
}

/// What the scan and the patch say about one conflict, gathered on the UI
/// thread; reading its versions is left to [`load`].
struct Input {
    name: String,
    merged: bool,
    saved: Option<String>,
    kind: Kind,
    /// What the patch held for it when the sheet opened; `None` when the
    /// patch wasn't open to look in.
    entry: Option<Entry>,
}

/// The patch's entry for a conflict, to tell whether it changed meanwhile.
#[derive(Debug, Clone, PartialEq)]
enum Entry {
    Object(Option<Merge>),
    File(Option<FileMerge>),
}

enum Kind {
    Object {
        category: String,
        /// (scanned position, (mod id, name, folder, file)) for each mod defining it.
        origins: Vec<(usize, (String, String, PathBuf, String))>,
        /// The mod the game takes it from today: (scanned position, name, why).
        winner: Option<(usize, String, Reason)>,
        replace_path_mods: Vec<String>,
    },
    File {
        origins: Vec<(String, String, PathBuf)>,
        replace_path_mods: Vec<String>,
    },
}

/// What loading needs besides the conflicts themselves.
struct Shared {
    roots: Vec<ScriptRoot>,
    game_dir: Option<PathBuf>,
    game_version: Option<String>,
}

/// One conflicting object, read and ready to merge.
#[derive(Debug, Clone)]
struct ObjectJob {
    category: String,
    key: String,
    ctx: MergeContext,
    /// The game's version, unless a mod's `replace_path` drops it.
    vanilla: Option<Source>,
    sources: Vec<Source>,
    prints: Vec<Print>,
    /// A version that needs no AI.
    resolved: Option<Resolved>,
}

/// One conflicting object of a file.
#[derive(Debug, Clone)]
struct Conflict {
    item: usize,
    ctx: MergeContext,
    vanilla: Option<Source>,
    sources: Vec<Source>,
}

/// One overridden file, planned object by object.
#[derive(Debug, Clone)]
struct FileJob {
    path: String,
    plan: Plan,
    prints: Vec<Print>,
    conflicts: Vec<Conflict>,
}

#[derive(Debug, Clone)]
enum Unit {
    Object(Box<ObjectJob>),
    File(Box<FileJob>),
    /// Nothing that can be merged.
    Nothing,
}

#[derive(Debug, Clone)]
struct Prepared {
    /// What the row is called: the object's key, or the file's name.
    title: String,
    subtitle: String,
    merged: bool,
    /// The merge already saved in the patch, if any.
    saved: Option<String>,
    unit: Unit,
    /// Whether it can be saved without the AI.
    free: bool,
    /// How many AI calls it takes.
    calls: usize,
    estimate: Estimate,
}

#[derive(Debug, Clone)]
pub struct Ready {
    rows: Vec<Prepared>,
    provider: Option<Provider>,
}

/// How a background merge ended.
#[derive(Debug, Clone)]
pub enum Finished {
    Object(Result<Checked, String>),
    File(FileRun),
    Crashed,
}

/// What merging a file's conflicting objects produced.
#[derive(Debug, Clone)]
pub struct FileRun {
    plan: Plan,
    staged: StagedScripts,
    merged: usize,
    /// Objects that kept the last mod's version, and why.
    problems: Vec<String>,
    ai_calls: usize,
    used: Usage,
    counted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    Loading,
    Ready,
    Running,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RowState {
    Idle,
    Merging,
    Saved {
        note: String,
        tooltip: String,
    },
    Skipped {
        note: String,
        tooltip: String,
    },
    /// A file saved with some objects left unmerged, and why.
    Partial(String),
    Failed(String),
}

struct Row {
    prepared: Prepared,
    selected: bool,
    state: RowState,
    thinking: String,
    result: Option<String>,
    shown: bool,
}

impl Row {
    fn new(prepared: Prepared) -> Self {
        let selected = !prepared.merged && prepared.selectable();
        let result = prepared.saved.clone();
        Self {
            prepared,
            selected,
            state: RowState::Idle,
            thinking: String::new(),
            result,
            shown: false,
        }
    }
}

impl Prepared {
    fn selectable(&self) -> bool {
        !matches!(self.unit, Unit::Nothing)
    }
}

/// Which rows to merge, and in what order.
fn chosen(rows: &[Row]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, r)| r.selected && r.prepared.selectable())
        .map(|(i, _)| i)
        .collect()
}

/// What the ticked rows add up to.
#[derive(Debug, Default, PartialEq)]
struct Summary {
    count: usize,
    free: usize,
    calls: usize,
    estimate: Estimate,
}

fn summarize(rows: &[Row]) -> Summary {
    let mut summary = Summary::default();
    for row in chosen(rows).into_iter().map(|i| &rows[i]) {
        summary.count += 1;
        summary.free += usize::from(row.prepared.free);
        summary.calls += row.prepared.calls;
        summary.estimate += row.prepared.estimate;
    }
    summary
}

/// The rows of a run not started yet and those in progress. The queue is
/// popped one row at a time, and Stop empties it.
#[derive(Debug)]
struct Batch {
    pending: VecDeque<usize>,
    active: Vec<usize>,
    parallel: usize,
    total: usize,
    finished: usize,
}

impl Batch {
    fn new(rows: Vec<usize>, parallel: usize) -> Self {
        let total = rows.len();
        Self {
            pending: rows.into(),
            active: Vec::new(),
            parallel: parallel.clamp(1, total.max(1)),
            total,
            finished: 0,
        }
    }

    /// The next row to start, if a merge slot is free.
    fn take(&mut self) -> Option<usize> {
        if self.active.len() >= self.parallel {
            return None;
        }
        let next = self.pending.pop_front()?;
        self.active.push(next);
        Some(next)
    }

    fn done(&mut self, row: usize) {
        if let Some(at) = self.active.iter().position(|&r| r == row) {
            self.active.remove(at);
            self.finished += 1;
        }
    }

    /// Starts no more; returns how many rows were left unstarted.
    fn stop(&mut self) -> usize {
        let left = self.pending.len();
        self.pending.clear();
        left
    }

    fn is_over(&self) -> bool {
        self.pending.is_empty() && self.active.is_empty()
    }
}

#[derive(Default)]
struct Totals {
    saved: usize,
    failed: usize,
    /// Files saved with some conflicting objects left unmerged.
    partial: usize,
    without_ai: usize,
    ai_calls: usize,
    used: Usage,
    /// Whether the provider reported any usage.
    counted: bool,
    /// Rows never started because the run was stopped.
    not_merged: usize,
}

pub struct State {
    title: String,
    run: u64,
    stage: Stage,
    rows: Vec<Row>,
    provider: Option<Provider>,
    parallel: usize,
    price: Option<Price>,
    price_known: bool,
    batch: Option<Batch>,
    totals: Totals,
    backed_up: bool,
    /// Stop was pressed: nothing more starts, and what's running finishes.
    stopping: bool,
    /// Set by Stop; a file being merged leaves its remaining objects alone.
    stop: CancelToken,
    /// What the patch held for each row when the sheet opened.
    baselines: Vec<Option<Entry>>,
    /// The collection and patch folder the run started on; nothing is saved
    /// once either has changed.
    context: Option<(String, PathBuf)>,
    visible: bool,
    files: bool,
    /// Why nothing could be loaded, if so.
    problem: Option<String>,
}

impl State {
    /// Opens Merge All for `picks`, the conflicts of the folder `title`
    /// that aren't ignored, and starts reading every version.
    pub fn open(analysis: &Arc<Analysis>, library: &Library, title: String, picks: &[Pick]) -> (Self, Task<Message>) {
        let picks = select(picks);
        let files = matches!(picks.first(), Some(Pick::File(_)));
        let inputs: Vec<Input> = picks.iter().filter_map(|&pick| input(analysis, library, pick)).collect();
        let baselines = inputs.iter().map(|input| input.entry.clone()).collect();
        let shared = Shared {
            roots: analysis
                .roots
                .iter()
                .enumerate()
                .filter_map(|(at, root)| {
                    Some(ScriptRoot {
                        id: analysis.ids.get(at)?.clone(),
                        label: analysis.names.get(at)?.clone(),
                        root: root.clone()?,
                    })
                })
                .collect(),
            game_dir: library.game_dir(),
            game_version: library.game_version().map(str::to_owned),
        };
        let state = Self::loading(title, files, library.settings.merges_at_once(), baselines, patch_context(library));
        let run = state.run;
        let settings = library.settings.clone();
        let task = Task::perform(
            async move { tokio::task::spawn_blocking(move || load(&shared, inputs, settings)).await.ok() },
            move |ready| match ready {
                Some(ready) => Message::Loaded(run, Box::new(ready)),
                None => Message::Loaded(
                    run,
                    Box::new(Ready {
                        rows: Vec::new(),
                        provider: None,
                    }),
                ),
            },
        );
        (state, task)
    }

    fn loading(title: String, files: bool, parallel: usize, baselines: Vec<Option<Entry>>, context: Option<(String, PathBuf)>) -> Self {
        Self {
            title,
            run: next_run(),
            stage: Stage::Loading,
            rows: Vec::new(),
            provider: None,
            parallel,
            price: None,
            price_known: false,
            batch: None,
            totals: Totals::default(),
            backed_up: false,
            stopping: false,
            stop: CancelToken::new(),
            baselines,
            context,
            visible: true,
            files,
            problem: None,
        }
    }

    /// Whether the run is merging, with the sheet shown or not.
    pub fn is_running(&self) -> bool {
        self.stage == Stage::Running
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// How far a run is: (rows finished, rows in the run).
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.batch.as_ref().map(|b| (b.finished, b.total))
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Vec<Event>) {
        let mut events = Vec::new();
        let task = match message {
            Message::Loaded(run, ready) if run == self.run && self.stage == Stage::Loading => {
                let Ready { rows, provider } = *ready;
                if rows.is_empty() {
                    self.problem = Some(t!("Nothing could be read to merge"));
                }
                self.rows = rows.into_iter().map(Row::new).collect();
                self.provider = provider.clone();
                self.stage = Stage::Ready;
                match provider {
                    Some(provider) => Task::perform(
                        async move { tokio::task::spawn_blocking(move || ai::price(&provider)).await.ok().flatten() },
                        move |price| Message::Price(run, price),
                    ),
                    None => Task::none(),
                }
            }
            Message::Price(run, price) if run == self.run => {
                self.price = price;
                self.price_known = true;
                Task::none()
            }
            Message::Toggle(i) => {
                if self.stage == Stage::Ready
                    && let Some(row) = self.rows.get_mut(i).filter(|r| r.prepared.selectable())
                {
                    row.selected = !row.selected;
                }
                Task::none()
            }
            Message::SelectAll(on) => {
                if self.stage == Stage::Ready {
                    for row in self.rows.iter_mut().filter(|r| r.prepared.selectable()) {
                        row.selected = on;
                    }
                }
                Task::none()
            }
            Message::Start => self.start(library, &mut events),
            Message::Stop => {
                if self.stage == Stage::Running {
                    self.stopping = true;
                    self.stop.cancel();
                    if let Some(batch) = &mut self.batch {
                        self.totals.not_merged += batch.stop();
                    }
                }
                self.finish_if_over(&mut events)
            }
            Message::Stream(run, i, progress) => {
                if run == self.run
                    && let Some(row) = self.rows.get_mut(i)
                    && let Progress::Thinking(piece) = progress
                {
                    push_thinking(&mut row.thinking, &piece);
                }
                Task::none()
            }
            Message::Done(run, i, finished) if run == self.run => {
                self.merged(library, i, *finished);
                if let Some(batch) = &mut self.batch {
                    batch.done(i);
                }
                let next = self.pump(library);
                Task::batch([next, self.finish_if_over(&mut events)])
            }
            Message::Show(i) => {
                if let Some(row) = self.rows.get_mut(i).filter(|r| r.result.is_some()) {
                    row.shown = !row.shown;
                }
                Task::none()
            }
            Message::Close if self.stage == Stage::Running => {
                self.visible = false;
                events.push(Event::Hidden);
                Task::none()
            }
            Message::Close => {
                self.run = next_run();
                events.push(Event::Closed);
                Task::none()
            }
            Message::Reopen => {
                self.visible = true;
                Task::none()
            }
            Message::Loaded(..) | Message::Price(..) | Message::Done(..) => Task::none(),
        };
        (task, events)
    }

    fn start(&mut self, library: &mut Library, events: &mut Vec<Event>) -> Task<Message> {
        if self.stage != Stage::Ready {
            return Task::none();
        }
        let rows = chosen(&self.rows);
        if rows.is_empty() {
            return Task::none();
        }
        if rows.iter().any(|&i| self.rows[i].prepared.calls > 0) && self.provider.is_none() {
            events.push(Event::SetUpAi);
            return Task::none();
        }
        self.stage = Stage::Running;
        self.batch = Some(Batch::new(rows, self.parallel));
        let task = self.pump(library);
        Task::batch([task, self.finish_if_over(events)])
    }

    /// Starts rows from the queue while merge slots are free. Rows that need
    /// no AI are saved on the spot.
    fn pump(&mut self, library: &mut Library) -> Task<Message> {
        let mut tasks = Vec::new();
        while let Some(i) = self.batch.as_mut().and_then(Batch::take) {
            match self.begin(library, i) {
                Some(task) => tasks.push(task),
                None => {
                    if let Some(batch) = &mut self.batch {
                        batch.done(i);
                    }
                }
            }
        }
        Task::batch(tasks)
    }

    /// Ends the run once nothing is queued or merging. A run whose sheet was
    /// closed is dropped with a notice, as nobody is left to read its results.
    fn finish_if_over(&mut self, events: &mut Vec<Event>) -> Task<Message> {
        if self.stage == Stage::Running && self.batch.as_ref().is_some_and(Batch::is_over) {
            self.stage = Stage::Done;
            let total = self.batch.as_ref().map_or(0, |b| b.total);
            events.push(Event::Notice(
                tf!("Merged {saved} of {total}", saved = self.totals.saved, total = total),
                self.totals.saved == 0 && total > 0,
            ));
            if !self.visible {
                events.push(Event::Closed);
            }
        }
        Task::none()
    }

    /// Starts row `i`: `Some` when it needs a background merge, `None` when
    /// it was settled right here.
    fn begin(&mut self, library: &mut Library, i: usize) -> Option<Task<Message>> {
        let unit = self.rows[i].prepared.unit.clone();
        match unit {
            Unit::Object(job) if job.resolved.is_some() => {
                self.save_without_ai(library, i, &job);
                None
            }
            Unit::File(job) if job.conflicts.is_empty() => {
                self.save_combined(library, i, &job);
                None
            }
            Unit::Object(job) => {
                let provider = self.provider.clone()?;
                self.mark_merging(i);
                Some(spawn(self.run, i, move |on| {
                    Finished::Object(ai::merge_checked_cancellable(
                        &provider,
                        &job.ctx,
                        job.vanilla.as_ref(),
                        &job.sources,
                        None,
                        None,
                        on,
                    ))
                }))
            }
            Unit::File(job) => {
                let provider = self.provider.clone()?;
                self.mark_merging(i);
                let stop = self.stop.clone();
                Some(spawn(self.run, i, move |on| Finished::File(merge_file(&provider, *job, &stop, on))))
            }
            Unit::Nothing => None,
        }
    }

    fn mark_merging(&mut self, i: usize) {
        let row = &mut self.rows[i];
        row.state = RowState::Merging;
        row.thinking.clear();
        row.shown = false;
    }

    /// Refuses to save over a patch entry that changed since the sheet
    /// opened, which would silently discard that change.
    fn unchanged(&self, library: &Library, i: usize) -> Result<(), String> {
        let now = patch_context(library);
        if now.is_none() || now != self.context {
            return Err(t!("The collection changed since Merge All started, so this result was not saved"));
        }
        let (Some(Some(baseline)), Some(patch)) = (self.baselines.get(i), library.patch.as_ref()) else {
            return Ok(());
        };
        if entry_unchanged(baseline, &self.rows[i].prepared.unit, patch) {
            Ok(())
        } else {
            Err(t!("The merge in the patch changed since Merge All started, so this result was not saved"))
        }
    }

    fn save_without_ai(&mut self, library: &mut Library, i: usize, job: &ObjectJob) {
        let Some(resolved) = &job.resolved else { return };
        let text = job.sources[resolved.index].text.clone();
        self.rows[i].result = Some(text.clone());
        let script = match merge_dialog::validate_with_sources(&job.category, &job.key, &text, job.vanilla.as_ref(), &job.sources) {
            Ok(s) => s,
            Err(e) => {
                self.settle(i, RowState::Failed(e));
                return;
            }
        };
        if let Some(winner) = drukhal_core::merge::validate::redundant_winner_label(&job.category, &script, &job.sources) {
            self.settle(
                i,
                RowState::Skipped {
                    note: tf!("Skipped: {name} already wins with this definition", name = winner),
                    tooltip: t!("Not written to the patch because it is identical to the winning mod"),
                },
            );
            return;
        }
        let outcome = self
            .unchanged(library, i)
            .and_then(|()| self.ensure_backup(library))
            .and_then(|()| library.save_merge(&job.category, &job.key, &script, job.prints.clone()));
        if outcome.is_ok() {
            self.totals.without_ai += 1;
        }
        self.settle(
            i,
            match outcome {
                Ok(_) => RowState::Saved {
                    note: tf!("Used as it is: {reason}", reason = resolved.reason.as_str()),
                    tooltip: t!("Saved to the patch without AI"),
                },
                Err(e) => RowState::Failed(e),
            },
        );
    }

    fn save_combined(&mut self, library: &mut Library, i: usize, job: &FileJob) {
        let outcome = self
            .unchanged(library, i)
            .and_then(|()| save_file(self, library, job, &job.plan, &StagedScripts::default(), false));
        if outcome.is_ok() {
            self.totals.without_ai += 1;
        }
        self.rows[i].result = Some(job.plan.render());
        self.settle(
            i,
            match outcome {
                Ok(()) => RowState::Saved {
                    note: t!("Combined without AI"),
                    tooltip: t!("Merged into the patch"),
                },
                Err(e) => RowState::Failed(e),
            },
        );
    }

    /// Takes the result of the background merge of row `i`, saving it.
    fn merged(&mut self, library: &mut Library, i: usize, finished: Finished) {
        if i >= self.rows.len() {
            return;
        }
        let state = match finished {
            Finished::Crashed => RowState::Failed(t!("The merge failed unexpectedly")),
            Finished::Object(result) => match result {
                Err(e) => RowState::Failed(e),
                Ok(checked) => self.save_merged_object(library, i, checked),
            },
            Finished::File(run) => self.save_merged_file(library, i, run),
        };
        self.settle(i, state);
    }

    fn count(&mut self, calls: usize, used: Option<Usage>) {
        self.totals.ai_calls += calls;
        if let Some(used) = used {
            self.totals.used += used;
            self.totals.counted = true;
        }
    }

    fn save_merged_object(&mut self, library: &mut Library, i: usize, checked: Checked) -> RowState {
        let Unit::Object(job) = self.rows[i].prepared.unit.clone() else {
            return RowState::Failed(t!("The merge failed unexpectedly"));
        };
        self.count(1 + usize::from(checked.retried) + checked.scripts.len(), checked.merged.usage);
        // Shown even when rejected, to see what went wrong.
        self.rows[i].result = Some(checked.merged.script.clone());
        let script = match checked
            .script
            .clone()
            .map_err(|e| tf!("The model's result was rejected, even after a correction: {error}", error = e.as_str()))
        {
            Ok(s) => s,
            Err(e) => return RowState::Failed(e),
        };
        if let Some(winner) = drukhal_core::merge::validate::redundant_winner_label(&job.category, &script, &job.sources) {
            return RowState::Skipped {
                note: tf!("Skipped: {name} already wins with this definition", name = winner),
                tooltip: t!("Not written to the patch because it is identical to the winning mod"),
            };
        }
        let saved = (|| {
            self.unchanged(library, i)?;
            self.ensure_backup(library)?;
            library
                .save_merge_with_scripts(&job.category, &job.key, &script, job.prints.clone(), &checked.scripts)
                .map(drop)
        })();
        if let Err(e) = saved {
            return RowState::Failed(e);
        }
        let mut notes = checked.merged.notes.clone();
        if !checked.scripts.is_empty() {
            notes.push_str(&tnf!(
                " · {count} replaced inline script merged",
                " · {count} replaced inline scripts merged",
                count = checked.scripts.len()
            ));
        }
        let note = if checked.retried {
            tf!("Corrected after a rejected first try. {notes}", notes = notes.as_str())
                .trim_end()
                .to_owned()
        } else {
            notes
        };
        RowState::Saved {
            note,
            tooltip: t!("Merged into the patch"),
        }
    }

    fn save_merged_file(&mut self, library: &mut Library, i: usize, run: FileRun) -> RowState {
        let Unit::File(job) = self.rows[i].prepared.unit.clone() else {
            return RowState::Failed(t!("The merge failed unexpectedly"));
        };
        self.count(run.ai_calls, run.counted.then_some(run.used));
        self.rows[i].result = Some(run.plan.render());
        if let Err(e) = self
            .unchanged(library, i)
            .and_then(|()| save_file(self, library, &job, &run.plan, &run.staged, !job.conflicts.is_empty()))
        {
            return RowState::Failed(e);
        }
        if run.problems.is_empty() {
            return RowState::Saved {
                note: tnf!("Merged {count} conflicting object", "Merged {count} conflicting objects", count = run.merged),
                tooltip: t!("Merged into the patch"),
            };
        }
        let problems = run.problems.join("; ");
        RowState::Partial(tf!(
            "Saved, but {objects} the last mod's version: {problems}",
            objects = tnf!("{count} object keeps", "{count} objects keep", count = run.problems.len()),
            problems = problems.as_str()
        ))
    }

    /// Records how row `i` ended.
    fn settle(&mut self, i: usize, state: RowState) {
        match &state {
            RowState::Saved { .. } => self.totals.saved += 1,
            RowState::Partial(_) => {
                self.totals.saved += 1;
                self.totals.partial += 1;
            }
            RowState::Failed(_) => self.totals.failed += 1,
            RowState::Idle | RowState::Merging | RowState::Skipped { .. } => {}
        }
        let row = &mut self.rows[i];
        row.state = state;
        row.thinking.clear();
    }

    /// Backs the patch up before the run's first save.
    fn ensure_backup(&mut self, library: &mut Library) -> Result<(), String> {
        if !self.backed_up {
            library.backup_patch(&snapshot::before_merge_all(&self.title))?;
            self.backed_up = true;
        }
        Ok(())
    }

    pub fn view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let model = self
            .provider
            .as_ref()
            .map_or_else(|| t!("No AI provider set up"), |provider| tf!("with {model}", model = provider.model_name()));
        let action: Element<'a, Message> = match self.stage {
            Stage::Running => {
                let stopping = self.stopping;
                let stop = button(text(if stopping { t!("Stopping…") } else { t!("Stop") }).size(14))
                    .padding([10, 18])
                    .on_press_maybe((!stopping).then_some(Message::Stop))
                    .style(move |_, s| pill(p.container_high, p.on_window, s));
                tooltip(stop, text(t!("Stop after the object being merged")).size(12), tooltip::Position::Bottom).into()
            }
            Stage::Ready => {
                let summary = summarize(&self.rows);
                let label = if summary.count == 0 {
                    t!("Merge")
                } else if summary.calls > 0 && self.provider.is_none() {
                    t!("Set Up AI…")
                } else if self.files {
                    tnf!("Merge {count} File", "Merge {count} Files", count = summary.count)
                } else {
                    tnf!("Merge {count} Object", "Merge {count} Objects", count = summary.count)
                };
                button(text(label).size(14).color(c(p.on_accent)))
                    .padding([10, 18])
                    .on_press_maybe((summary.count > 0).then_some(Message::Start))
                    .style(move |_, s| pill(p.accent, p.on_accent, s))
                    .into()
            }
            Stage::Loading | Stage::Done => space().into(),
        };
        let close = button(text(if self.stage == Stage::Running { t!("Hide") } else { t!("Close") }).size(14))
            .padding([10, 18])
            .on_press(Message::Close)
            .style(move |_, s| ghost(p.on_window, s));
        let head = row![
            column![
                text(tf!("Merge {title}", title = self.title.as_str())).size(20),
                text(model).size(12).color(c(p.muted))
            ]
            .spacing(2)
            .width(Fill),
            action,
            close,
        ]
        .spacing(8)
        .align_y(iced::Center);

        let mut body = column![head, self.overview(p)].spacing(12);
        if let Some(problem) = &self.problem {
            body = body.push(banner(p, problem.clone(), p.error));
        }
        if self.stage == Stage::Ready && self.rows.len() > 1 {
            let all = self.rows.iter().filter(|r| r.prepared.selectable()).all(|r| r.selected);
            body = body.push(row![
                button(text(if all { t!("Select None") } else { t!("Select All") }).size(13))
                    .padding([6, 14])
                    .on_press(Message::SelectAll(!all))
                    .style(move |_, s| ghost(p.accent, s))
            ]);
        }
        let mut list = column![].spacing(6);
        for (i, row) in self.rows.iter().enumerate() {
            list = list.push(self.row_view(p, i, row));
        }
        body = body.push(scrollable(list).height(Fill));
        container(body)
            .padding(12)
            .width(Fill)
            .height(Fill)
            .style(move |_| surface(p.window, p.on_window, 0.0))
            .into()
    }

    /// The call count and cost before the run, the progress during it, and
    /// the tally after.
    fn overview<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let (summary, detail) = match self.stage {
            Stage::Loading => (t!("Reading every version…"), String::new()),
            Stage::Ready => self.estimate_lines(),
            Stage::Running | Stage::Done => self.progress_lines(),
        };
        let mut lines = column![text(summary).size(14)].spacing(4);
        if !detail.is_empty() {
            lines = lines.push(text(detail).size(12).color(c(p.muted)));
        }
        if let Some(batch) = &self.batch {
            let fraction = if self.stage == Stage::Done {
                batch.total as f32
            } else {
                batch.finished as f32
            };
            lines = lines.push(progress_bar(0.0..=batch.total.max(1) as f32, fraction).girth(6));
        }
        container(lines)
            .padding([12, 16])
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 28.0))
            .into()
    }

    fn estimate_lines(&self) -> (String, String) {
        let summary = summarize(&self.rows);
        if summary.count == 0 {
            return (t!("Nothing selected to merge"), String::new());
        }
        if summary.calls == 0 {
            return if self.files {
                (
                    tnf!(
                        "No AI calls needed · {count} file can be combined as they are",
                        "No AI calls needed · {count} files can be combined as they are",
                        count = summary.free
                    ),
                    t!("In each of these, every object is the same in every copy, only in some of them, or changed by only one mod."),
                )
            } else {
                (
                    tnf!(
                        "No AI calls needed · {count} version can be used as it is",
                        "No AI calls needed · {count} versions can be used as they are",
                        count = summary.free
                    ),
                    t!("Each of these was changed by only one mod, or is the same in every mod."),
                )
            };
        }
        let without_ai = if summary.free > 0 {
            tf!(" · {count} without AI", count = summary.free)
        } else {
            String::new()
        };
        let calls = tnf!("{count} AI call", "{count} AI calls", count = summary.calls);
        let total = summary.estimate;
        let line = tf!(
            "{calls}{without_ai} · about {input} tokens in, {low}–{high} out",
            calls = calls.as_str(),
            without_ai = without_ai.as_str(),
            input = tokens(total.input),
            low = tokens(total.output_low),
            high = tokens(total.output_high)
        );
        let detail = match (self.price, self.price_known) {
            (Some(price), _) => tf!(
                "Estimated cost: {low} to {high}, depending on how much the model thinks. Prices: ${input:.3} per million tokens in, ${output:.3} out.",
                low = dollars(price.cost(total.input, total.output_low)),
                high = dollars(price.cost(total.input, total.output_high)),
                input = price.input,
                output = price.output
            ),
            (None, true) => t!("The provider doesn't publish this model's price, so the cost can't be estimated."),
            (None, false) => t!("Looking up the model's price…"),
        };
        (line, detail)
    }

    fn progress_lines(&self) -> (String, String) {
        let Some(batch) = &self.batch else { return (String::new(), String::new()) };
        let totals = &self.totals;
        if self.stage == Stage::Running {
            let active: Vec<&str> = batch.active.iter().map(|&i| self.rows[i].prepared.title.as_str()).collect();
            let progress = match active.as_slice() {
                [] => tf!("{done} of {total} done", done = batch.finished, total = batch.total),
                [name] => tf!("Merging {done} of {total}: {key}", done = batch.finished + 1, total = batch.total, key = *name),
                many => tf!(
                    "{done} of {total} done · merging {count} at once",
                    done = batch.finished,
                    total = batch.total,
                    count = many.len()
                ),
            };
            return (progress, String::new());
        }
        let mut line = tf!("Merged {saved} of {total}", saved = totals.saved, total = batch.total);
        if totals.without_ai > 0 {
            line.push_str(&tf!(" · {count} without AI", count = totals.without_ai));
        }
        if totals.partial > 0 {
            line.push_str(&tf!(" · {count} with objects left unmerged", count = totals.partial));
        }
        if totals.failed > 0 {
            line.push_str(&tf!(" · {count} failed", count = totals.failed));
        }
        if totals.not_merged > 0 {
            line.push_str(&tf!(" · Stopped · {count} not merged", count = totals.not_merged));
        }
        let used = if totals.ai_calls == 0 {
            t!("No AI calls were needed")
        } else if totals.counted {
            let cost = totals.used.cost.map(|cost| tf!(" · cost {cost}", cost = dollars(cost))).unwrap_or_default();
            tf!(
                "Used {input} tokens in and {output} out{cost}",
                input = tokens(totals.used.input),
                output = tokens(totals.used.output),
                cost = cost.as_str()
            )
        } else {
            t!("The provider didn't report token usage")
        };
        (line, used)
    }

    fn row_view<'a>(&'a self, p: &'a Palette, i: usize, row: &'a Row) -> Element<'a, Message> {
        let lead: Element<'a, Message> = match (&self.stage, &row.state) {
            (Stage::Ready, _) => checkbox(row.selected)
                .on_toggle_maybe(row.prepared.selectable().then_some(move |_| Message::Toggle(i)))
                .into(),
            (_, RowState::Merging) => text("…").size(16).color(c(p.accent)).into(),
            (_, RowState::Saved { .. }) => icon(icons::OK, 18, p.success),
            (_, RowState::Skipped { .. }) => icon(icons::OK, 18, p.muted),
            (_, RowState::Partial(_) | RowState::Failed(_)) => icon(icons::WARNING, 18, p.warning),
            (_, RowState::Idle) => space().width(18).into(),
        };
        let subtitle = match &row.state {
            RowState::Saved { note, .. } | RowState::Skipped { note, .. } if !note.is_empty() => note.clone(),
            RowState::Partial(note) | RowState::Failed(note) => note.clone(),
            _ => row.prepared.subtitle.clone(),
        };
        let title = row.prepared.title.as_str();
        let mut line = row![
            lead,
            column![text(title).font(MONO).size(13), text(subtitle).size(12).color(c(p.muted))]
                .spacing(2)
                .width(Fill)
        ]
        .spacing(12)
        .align_y(iced::Center);
        if row.result.is_some() {
            line = line.push(
                button(icon(if row.shown { icons::HIDE } else { icons::REVEAL }, 16, p.on_window))
                    .padding(8)
                    .on_press(Message::Show(i))
                    .style(move |_, s| ghost(p.on_window, s)),
            );
        }
        let mut card = column![line].spacing(8);
        if row.state == RowState::Merging {
            let thinking = tail(&row.thinking, 3, 360);
            if !thinking.is_empty() {
                card = card.push(text(thinking).size(12).color(c(p.muted)));
            }
        }
        if row.shown
            && let Some(result) = &row.result
        {
            card = card.push(
                container(scrollable(text(result.as_str()).font(MONO).size(12)).height(iced::Length::Shrink))
                    .padding(10)
                    .max_height(360)
                    .width(Fill)
                    .style(move |_| surface(p.window, p.on_window, 20.0)),
            );
        }
        container(card)
            .padding([10, 14])
            .width(Fill)
            .style(move |_| surface(p.container_low, p.on_window, 28.0))
            .into()
    }
}

/// What the scan and the patch say about `pick`, if it's still in the scan.
fn input(analysis: &Analysis, library: &Library, pick: Pick) -> Option<Input> {
    match pick {
        Pick::Object(i) => {
            let object = analysis.report.objects.get(i)?;
            let stale = library.stale.iter().any(|s| {
                s.object
                    .as_ref()
                    .is_some_and(|(category, key)| *category == object.category && *key == object.key)
            });
            let saved = library
                .patch
                .as_ref()
                .and_then(|p| p.get(&object.category, &object.key))
                .map(|m| m.script.clone());
            let origins = object
                .definitions
                .iter()
                .filter_map(|d| {
                    Some((
                        d.mod_position,
                        (
                            analysis.ids.get(d.mod_position)?.clone(),
                            analysis.names.get(d.mod_position)?.clone(),
                            analysis.roots.get(d.mod_position)?.clone()?,
                            d.file.clone(),
                        ),
                    ))
                })
                .collect();
            let winner = object.winner().and_then(|(w, reason)| {
                let d = object.definitions.get(w)?;
                Some((d.mod_position, analysis.names.get(d.mod_position)?.clone(), reason))
            });
            let entry = library.patch.as_ref().map(|p| Entry::Object(p.get(&object.category, &object.key).cloned()));
            Some(Input {
                name: object.key.clone(),
                merged: saved.is_some() && !stale,
                saved,
                entry,
                kind: Kind::Object {
                    category: object.category.clone(),
                    origins,
                    winner,
                    replace_path_mods: replace_path_mods(analysis, &object.category),
                },
            })
        }
        Pick::File(i) => {
            let file = analysis.report.files.get(i)?;
            let stale = library
                .stale
                .iter()
                .any(|s| s.object.is_none() && conflicts::vfs_paths_equal(&s.path, &file.path));
            let origins = file
                .mods
                .iter()
                .filter_map(|&m| Some((analysis.ids.get(m)?.clone(), analysis.names.get(m)?.clone(), analysis.roots.get(m)?.clone()?)))
                .collect();
            let folder = conflicts_folder(&file.path);
            let entry = library.patch.as_ref().map(|p| Entry::File(p.get_file(&file.path).cloned()));
            Some(Input {
                name: file.path.clone(),
                merged: library.merged_file(&file.path) && !stale,
                saved: None,
                kind: Kind::File {
                    origins,
                    replace_path_mods: replace_path_mods(analysis, &folder),
                },
                entry,
            })
        }
    }
}

/// The active collection and the folder of its open patch; `None` while the
/// patch isn't open.
pub(crate) fn patch_context(library: &Library) -> Option<(String, PathBuf)> {
    let patch = library.patch.as_ref()?;
    Some((library.collections.active.clone(), patch.target().root(&library.user_dir)))
}

/// Whether the patch still holds what `baseline` recorded for the row's unit.
fn entry_unchanged(baseline: &Entry, unit: &Unit, patch: &Patch) -> bool {
    match (baseline, unit) {
        (Entry::Object(was), Unit::Object(job)) => patch.get(&job.category, &job.key) == was.as_ref(),
        (Entry::File(was), Unit::File(job)) => patch.get_file(&job.path) == was.as_ref(),
        _ => true,
    }
}

fn conflicts_folder(path: &str) -> String {
    path.rsplit_once('/').map_or(String::new(), |(folder, _)| folder.to_owned())
}

fn replace_path_mods(analysis: &Analysis, folder: &str) -> Vec<String> {
    analysis
        .report
        .replace_path_mods(folder)
        .into_iter()
        .filter_map(|p| analysis.names.get(p).cloned())
        .collect()
}

/// Reads every version of every conflict, works out what each needs and
/// roughly what it costs, and finds the AI provider. Blocking.
fn load(shared: &Shared, inputs: Vec<Input>, settings: Settings) -> Ready {
    // The key lives in the system keyring; reading it can block.
    let settings = settings.with_keyring().settings;
    ai::set_instructions(&settings.ai_instructions);
    let provider = settings.ready_provider();

    let mut keys: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for input in &inputs {
        if let Kind::Object {
            category, replace_path_mods, ..
        } = &input.kind
            && replace_path_mods.is_empty()
        {
            keys.entry(category.as_str()).or_default().push(input.name.clone());
        }
    }
    let mut vanilla: HashMap<(String, String), Source> = HashMap::new();
    if let Some(game_dir) = &shared.game_dir {
        for (category, keys) in &keys {
            for (key, found) in source::vanilla_many(game_dir, category, keys) {
                vanilla.insert(((*category).to_owned(), key), found);
            }
        }
    }
    let rows = inputs
        .into_iter()
        .map(|input| match &input.kind {
            Kind::Object { category, .. } => {
                let found = vanilla.get(&(category.clone(), input.name.clone())).cloned();
                prepare_object(shared, input, found)
            }
            Kind::File { .. } => prepare_file(shared, input),
        })
        .collect();
    Ready { rows, provider }
}

fn already(merged: bool, subtitle: String) -> String {
    if merged {
        tf!("Already merged · {subtitle}", subtitle = subtitle.as_str())
    } else {
        subtitle
    }
}

fn prepare_object(shared: &Shared, input: Input, vanilla: Option<Source>) -> Prepared {
    let Input { name, merged, saved, kind, .. } = input;
    let Kind::Object {
        category,
        origins,
        winner,
        replace_path_mods,
    } = kind
    else {
        unreachable!("objects are prepared as objects")
    };
    let loaded = merge_dialog::load_with(&category, &name, vanilla, origins.iter().map(|(_, o)| o.clone()).collect());
    let nothing = |subtitle: String| Prepared {
        title: name.clone(),
        subtitle,
        merged,
        saved: saved.clone(),
        unit: Unit::Nothing,
        free: false,
        calls: 0,
        estimate: Estimate::default(),
    };
    if !loaded.mergeable() {
        let missing = loaded.missing.join(", ");
        return nothing(if missing.is_empty() {
            t!("Nothing to merge")
        } else {
            tf!("Could not find it in: {mods}", mods = missing.as_str())
        });
    }
    let has_replace = !replace_path_mods.is_empty();
    let positions: Vec<usize> = loaded
        .sources
        .iter()
        .map(|s| {
            origins
                .iter()
                .find(|(_, o)| o.1 == s.label && o.3 == s.file)
                .map_or(0, |(position, _)| *position)
        })
        .collect();
    let mut subtitle = loaded.sources.iter().map(|s| s.label.as_str()).collect::<Vec<_>>().join(" · ");
    let resolved = trivial::resolve_for(&category, loaded.vanilla.as_ref(), &loaded.sources, has_replace);
    let ai_vanilla = if has_replace { None } else { loaded.vanilla.clone() };
    let mut ctx = MergeContext {
        category: category.clone(),
        key: name.clone(),
        game_version: shared.game_version.clone(),
        is_fios: conflicts::is_fios(&category),
        winner,
        load_positions: positions,
        replace_path_mods,
        prints: loaded.prints.clone(),
        ..Default::default()
    };
    let (mut estimate, mut calls) = (Estimate::default(), 0);
    match &resolved {
        Some(r) => subtitle = tf!("No AI needed: {reason} · {subtitle}", reason = r.reason.as_str(), subtitle = subtitle.as_str()),
        None => {
            let versions: Vec<(String, String)> = loaded.sources.iter().map(|s| (s.label.clone(), s.text.clone())).collect();
            ctx.inline = inline_scripts::replacement_groups(
                loaded.vanilla.as_ref().map(|v| v.text.as_str()),
                &versions,
                &shared.roots,
                shared.game_dir.as_deref(),
            );
            calls = 1 + ctx.inline.iter().filter(|g| g.needs_merge()).count();
            estimate = ai::estimate(&ctx, ai_vanilla.as_ref(), &loaded.sources);
        }
    }
    let free = resolved.is_some();
    Prepared {
        title: name.clone(),
        subtitle: already(merged, subtitle),
        merged,
        saved,
        free,
        calls,
        estimate,
        unit: Unit::Object(Box::new(ObjectJob {
            category,
            key: name.clone(),
            ctx,
            vanilla: ai_vanilla,
            sources: loaded.sources,
            prints: loaded.prints,
            resolved,
        })),
    }
}

fn prepare_file(shared: &Shared, input: Input) -> Prepared {
    let Input { name, merged, kind, .. } = input;
    let Kind::File { origins, replace_path_mods } = kind else {
        unreachable!("files are prepared as files")
    };
    let title = name.rsplit_once('/').map_or(name.as_str(), |(_, file)| file).to_owned();
    let nothing = |subtitle: String| Prepared {
        title: title.clone(),
        subtitle,
        merged,
        saved: None,
        unit: Unit::Nothing,
        free: false,
        calls: 0,
        estimate: Estimate::default(),
    };
    if !file_merge::can_split(&name) {
        return nothing(t!("This kind of file can't be merged object by object"));
    }
    let (plan, prints) = match merge_dialog::load_objects(&name, &origins, shared.game_dir.as_deref()) {
        Ok(loaded) => loaded,
        Err(e) => return nothing(e),
    };
    let category = file_merge::category(&name);
    let mut estimate = Estimate::default();
    let mut conflict_list = Vec::new();
    for (item, found) in plan.conflicts() {
        let Piece::Conflict { sources, vanilla } = &found.status else { continue };
        let versions: Vec<(String, String)> = sources.iter().map(|s| (s.label.clone(), s.text.clone())).collect();
        let ctx = MergeContext {
            category: category.clone(),
            key: found.key.clone(),
            game_version: shared.game_version.clone(),
            is_fios: conflicts::is_fios(&category),
            replace_path_mods: replace_path_mods.clone(),
            prints: prints.clone(),
            inline: inline_scripts::replacement_groups(vanilla.as_ref().map(|v| v.text.as_str()), &versions, &shared.roots, shared.game_dir.as_deref()),
            ..Default::default()
        };
        let vanilla = if replace_path_mods.is_empty() { vanilla.clone() } else { None };
        estimate += ai::estimate(&ctx, vanilla.as_ref(), sources);
        conflict_list.push(Conflict {
            item,
            ctx,
            vanilla,
            sources: sources.clone(),
        });
    }
    let calls = conflict_list.len();
    Prepared {
        title,
        subtitle: already(merged, describe(&plan)),
        merged,
        saved: None,
        unit: Unit::File(Box::new(FileJob {
            path: name.clone(),
            plan,
            prints,
            conflicts: conflict_list,
        })),
        free: calls == 0,
        calls,
        estimate,
    }
}

/// How a plan combines the copies' objects, e.g. "12 objects kept as is ·
/// 2 conflicts to merge".
pub(crate) fn describe(plan: &Plan) -> String {
    let count = |test: fn(&Piece) -> bool| plan.items.iter().filter(|i| test(&i.status)).count();
    let (same, recovered, one, conflicts) = (
        count(|s| *s == Piece::Same),
        count(|s| matches!(s, Piece::Recovered(_))),
        count(|s| matches!(s, Piece::OneChange(_))),
        count(|s| matches!(s, Piece::Conflict { .. })),
    );
    let mut parts = vec![tnf!("{count} object kept as is", "{count} objects kept as is", count = same)];
    if recovered > 0 {
        parts.push(tf!("{count} recovered from overridden copies", count = recovered));
    }
    if one > 0 {
        parts.push(tf!("{count} taken from the only mod that changed them", count = one));
    }
    parts.push(if conflicts == 0 {
        t!("no conflicts")
    } else {
        tnf!("{count} conflict to merge", "{count} conflicts to merge", count = conflicts)
    });
    parts.join(" · ")
}

/// Merges a file's conflicting objects one after another. An object that
/// fails, or isn't reached because the run was stopped, keeps the last mod's
/// version, as it does in the game today.
fn merge_file(provider: &Provider, job: FileJob, stop: &CancelToken, on: &mut dyn FnMut(Progress)) -> FileRun {
    let FileJob { mut plan, conflicts, .. } = job;
    let mut run = FileRun {
        plan: plan.clone(),
        staged: StagedScripts::default(),
        merged: 0,
        problems: Vec::new(),
        ai_calls: 0,
        used: Usage::default(),
        counted: false,
    };
    for conflict in &conflicts {
        let key = conflict.ctx.key.clone();
        if stop.is_cancelled() {
            run.problems.push(tf!("{key}: not reached before the run was stopped", key = key.as_str()));
            continue;
        }
        let result = ai::merge_checked_cancellable(provider, &conflict.ctx, conflict.vanilla.as_ref(), &conflict.sources, None, None, on);
        let checked = match result {
            Ok(checked) => checked,
            Err(e) => {
                run.problems.push(tf!("{key}: {error}", key = key.as_str(), error = e.as_str()));
                continue;
            }
        };
        run.ai_calls += 1 + usize::from(checked.retried) + checked.scripts.len();
        if let Some(used) = checked.merged.usage {
            run.used += used;
            run.counted = true;
        }
        let merged = checked
            .script
            .clone()
            .map_err(|e| tf!("rejected, even after a correction: {error}", error = e.as_str()))
            .and_then(|script| plan.validate_item(conflict.item, &script));
        match merged {
            Ok(text) => {
                plan.items[conflict.item].text = text;
                plan.items[conflict.item].resolved = true;
                run.staged.stage(conflict.item, checked.scripts);
                run.merged += 1;
            }
            Err(e) => run.problems.push(tf!("{key}: {error}", key = key.as_str(), error = e.as_str())),
        }
    }
    run.plan = plan;
    run
}

/// Saves a file merge: the inline scripts it brought, the file, then which
/// scripts it uses. `record_scripts` is whether this run touched them.
fn save_file(state: &mut State, library: &mut Library, job: &FileJob, plan: &Plan, staged: &StagedScripts, record_scripts: bool) -> Result<(), String> {
    let contents = plan.render();
    let save = staged.prepare_save(&plan.category, &contents)?;
    state.ensure_backup(library)?;
    for script in &save.scripts {
        library.save_inline_script(&script.name, &script.script, script.prints.clone())?;
    }
    library.save_file_merge(&job.path, contents.as_bytes(), job.prints.clone())?;
    if record_scripts {
        library.set_file_scripts(&job.path, save.record_scripts.unwrap_or_default())?;
    }
    Ok(())
}

/// Runs `work` off the UI thread, streaming the model's reasoning to row `i`
/// while it runs.
fn spawn(run: u64, i: usize, work: impl FnOnce(&mut dyn FnMut(Progress)) -> Finished + Send + 'static) -> Task<Message> {
    let (tx, rx) = std::sync::mpsc::channel::<Progress>();
    Task::stream(iced::stream::channel(
        32,
        move |mut out: iced::futures::channel::mpsc::Sender<Message>| async move {
            use iced::futures::SinkExt;
            let job = tokio::task::spawn_blocking(move || {
                work(&mut |progress| {
                    let _ = tx.send(progress);
                })
            });
            loop {
                while let Ok(progress) = rx.try_recv() {
                    let _ = out.send(Message::Stream(run, i, progress)).await;
                }
                if job.is_finished() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            while let Ok(progress) = rx.try_recv() {
                let _ = out.send(Message::Stream(run, i, progress)).await;
            }
            let finished = job.await.unwrap_or(Finished::Crashed);
            let _ = out.send(Message::Done(run, i, Box::new(finished))).await;
        },
    ))
}

pub(crate) fn push_thinking(thinking: &mut String, piece: &str) {
    thinking.push_str(piece);
    if thinking.len() > 200_000 {
        let from = thinking.len() - 100_000;
        let at = (from..).find(|&i| thinking.is_char_boundary(i)).unwrap_or(from);
        thinking.drain(..at);
    }
}

/// The last `lines` non-empty lines of `text`, cut to the last `max` characters.
pub(crate) fn tail(text: &str, lines: usize, max: usize) -> String {
    let mut last: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).rev().take(lines).collect();
    last.reverse();
    let joined = last.join("\n");
    let count = joined.chars().count();
    if count <= max { joined } else { joined.chars().skip(count - max).collect() }
}

fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1_000.0),
        _ => format!("{:.2}M", n as f64 / 1_000_000.0),
    }
}

fn dollars(d: f64) -> String {
    if d < 0.01 { t!("under $0.01") } else { format!("${d:.2}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(name: &str, merged: bool, unit: Unit, calls: usize) -> Prepared {
        Prepared {
            title: name.into(),
            subtitle: String::new(),
            merged,
            saved: None,
            unit,
            free: calls == 0,
            calls,
            estimate: Estimate {
                input: 100,
                output_low: 10,
                output_high: 50,
            },
        }
    }

    fn object(name: &str) -> Unit {
        let source = |label: &str| Source {
            label: label.into(),
            file: "common/buildings/a.txt".into(),
            text: format!("{name} = {{ }}"),
        };
        Unit::Object(Box::new(ObjectJob {
            category: "common/buildings".into(),
            key: name.into(),
            ctx: MergeContext::default(),
            vanilla: None,
            sources: vec![source("A"), source("B")],
            prints: Vec::new(),
            resolved: None,
        }))
    }

    #[test]
    fn a_folder_with_objects_merges_the_objects_and_not_its_files() {
        let picks = [Pick::File(0), Pick::Object(3), Pick::Object(4)];

        assert_eq!(select(&picks), [Pick::Object(3), Pick::Object(4)]);
    }

    #[test]
    fn a_folder_of_files_merges_the_files() {
        assert_eq!(select(&[Pick::File(2), Pick::File(5)]), [Pick::File(2), Pick::File(5)]);
    }

    #[test]
    fn rows_already_merged_start_unticked_and_unmergeable_rows_cannot_be_ticked() {
        let rows = [
            Row::new(prepared("fresh", false, object("fresh"), 1)),
            Row::new(prepared("done", true, object("done"), 1)),
            Row::new(prepared("gone", false, Unit::Nothing, 0)),
        ];

        assert_eq!(rows.iter().map(|r| r.selected).collect::<Vec<_>>(), [true, false, false]);
        assert_eq!(chosen(&rows), [0]);
    }

    #[test]
    fn the_summary_adds_up_only_the_ticked_rows() {
        let mut rows = vec![
            Row::new(prepared("a", false, object("a"), 2)),
            Row::new(prepared("b", false, object("b"), 0)),
            Row::new(prepared("c", false, object("c"), 1)),
        ];
        rows[2].selected = false;

        let summary = summarize(&rows);

        assert_eq!((summary.count, summary.free, summary.calls), (2, 1, 2));
        assert_eq!(
            summary.estimate,
            Estimate {
                input: 200,
                output_low: 20,
                output_high: 100
            }
        );
    }

    #[test]
    fn the_queue_starts_rows_in_order_up_to_the_parallel_limit() {
        let mut batch = Batch::new(vec![4, 7, 9], 2);

        assert_eq!(batch.take(), Some(4));
        assert_eq!(batch.take(), Some(7));
        assert_eq!(batch.take(), None, "both merge slots are busy");
        batch.done(4);
        assert_eq!(batch.take(), Some(9));
        assert_eq!(batch.take(), None, "the queue is empty");
    }

    #[test]
    fn stop_starts_no_more_rows_but_lets_the_running_ones_finish() {
        let mut batch = Batch::new(vec![1, 2, 3, 4], 2);
        batch.take();
        batch.take();

        let left = batch.stop();

        assert_eq!(left, 2);
        assert_eq!(batch.take(), None);
        assert!(!batch.is_over(), "two merges are still running");
        batch.done(1);
        batch.done(2);
        assert!(batch.is_over());
        assert_eq!(batch.finished, 2);
    }

    #[test]
    fn more_workers_than_rows_still_runs_each_row_once() {
        let mut batch = Batch::new(vec![5], 8);

        assert_eq!(batch.take(), Some(5));
        assert_eq!(batch.take(), None);
    }

    #[test]
    fn tokens_and_dollars_are_short() {
        assert_eq!(tokens(950), "950");
        assert_eq!(tokens(12_345), "12.3k");
        assert_eq!(tokens(2_500_000), "2.50M");
        assert_eq!(dollars(1.234), "$1.23");
    }

    #[test]
    fn the_reasoning_shown_is_its_last_lines() {
        assert_eq!(tail("one\n\ntwo\nthree\nfour", 2, 100), "three\nfour");
    }

    fn free_object(key: &str) -> Prepared {
        let source = Source {
            label: "A".into(),
            file: "common/buildings/a.txt".into(),
            text: format!("{key} = {{ cost = 1 }}"),
        };
        let resolved = Some(Resolved {
            index: 0,
            reason: "only one mod changed it".into(),
        });
        let job = ObjectJob {
            category: "common/buildings".into(),
            key: key.into(),
            ctx: MergeContext::default(),
            vanilla: None,
            sources: vec![source],
            prints: Vec::new(),
            resolved,
        };
        prepared(key, false, Unit::Object(Box::new(job)), 0)
    }

    fn ai_object(key: &str) -> Prepared {
        let mut row = free_object(key);
        if let Unit::Object(job) = &mut row.unit {
            job.resolved = None;
        }
        row.free = false;
        row.calls = 1;
        row
    }

    fn provider() -> Provider {
        Provider::Anthropic {
            api_key: "key".into(),
            model: "model".into(),
        }
    }

    /// A library whose merged patch is open and already in the load order,
    /// so saving touches only the given folder.
    fn library_with_patch(name: &str) -> (PathBuf, Library) {
        let root = std::env::temp_dir().join(format!("drukhal-merge-all-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("user").join("mod")).unwrap();
        let mut collections = drukhal_core::mods::collections::Collections::starting_with(Vec::new());
        let active = collections.active.clone();
        collections.get_mut(&active).unwrap().patch = Some("drukhal_patch_test".into());
        let target = drukhal_core::merge::patch::Target::new("drukhal_patch_test", &active);
        let patch_mod = drukhal_core::mods::Mod {
            id: target.id(),
            descriptor: Default::default(),
            content: None,
            source: drukhal_core::mods::Source::Local,
            load_position: None,
            error: None,
            steam: None,
            requires: Vec::new(),
        };
        let mut state = drukhal_core::load_order_state::State::new(vec![patch_mod]);
        state.set_enabled(0, true);
        let mut library = Library {
            user_dir: root.join("user"),
            backup_dir: root.join("backups"),
            collections_path: root.join("collections.json"),
            settings_path: root.join("settings.json"),
            game: None,
            settings: Settings::default(),
            collections,
            state,
            error: None,
            issues: HashMap::new(),
            workshop_signals: HashMap::new(),
            patch: None,
            stale: Vec::new(),
            analysis: None,
            last_session: None,
            saves: 0,
            moving_patch: false,
        };
        library.open_patch();
        let user_dir = library.user_dir.clone();
        library
            .patch
            .as_mut()
            .unwrap()
            .save(&user_dir, None, "common/buildings", "seed", "seed = { cost = 1 }", Vec::new())
            .unwrap();
        (root, library)
    }

    fn loaded_state(library: &mut Library, rows: Vec<Prepared>, baselines: Vec<Option<Entry>>, provider: Option<Provider>) -> State {
        let mut state = State::loading("common/buildings".into(), false, 1, baselines, patch_context(library));
        let run = state.run;
        let _ = state.update(library, Message::Loaded(run, Box::new(Ready { rows, provider })));
        state
    }

    fn checked(script: &str) -> Checked {
        Checked {
            merged: ai::Merged {
                script: script.into(),
                notes: "kept both".into(),
                usage: None,
            },
            script: Ok(script.into()),
            problems: Vec::new(),
            retried: false,
            scripts: Vec::new(),
        }
    }

    #[test]
    fn a_run_that_saves_several_merges_backs_the_patch_up_once() {
        let (root, mut library) = library_with_patch("backup-once");
        let target = library.patch.as_ref().unwrap().target().clone();
        let mut state = loaded_state(&mut library, vec![free_object("lab"), free_object("farm")], vec![None, None], None);

        let (_, events) = state.update(&mut library, Message::Start);

        assert!(library.merged("common/buildings", "lab") && library.merged("common/buildings", "farm"));
        assert_eq!(snapshot::list(&library.backup_dir, &target).len(), 1);
        assert!(events.contains(&Event::Notice("Merged 2 of 2".into(), false)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_answer_from_an_earlier_run_is_ignored() {
        let (root, mut library) = library_with_patch("stale-run");
        let mut state = loaded_state(&mut library, vec![ai_object("lab")], vec![None], Some(provider()));
        let _ = state.update(&mut library, Message::Start);
        let stale = state.run + 1000;

        let _ = state.update(
            &mut library,
            Message::Done(stale, 0, Box::new(Finished::Object(Ok(checked("lab = { cost = 2 }"))))),
        );

        assert_eq!(state.rows[0].state, RowState::Merging);
        assert!(!library.merged("common/buildings", "lab"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stop_lets_the_merge_in_progress_finish_and_save() {
        let (root, mut library) = library_with_patch("stop-saves");
        let mut state = loaded_state(&mut library, vec![ai_object("lab"), ai_object("farm")], vec![None, None], Some(provider()));
        let _ = state.update(&mut library, Message::Start);
        let _ = state.update(&mut library, Message::Stop);
        let run = state.run;

        let (_, events) = state.update(
            &mut library,
            Message::Done(run, 0, Box::new(Finished::Object(Ok(checked("lab = { cost = 2 }"))))),
        );

        assert!(library.merged("common/buildings", "lab"));
        assert!(!library.merged("common/buildings", "farm"), "the queued one never started");
        assert!(!state.is_running());
        assert!(events.contains(&Event::Notice("Merged 1 of 2".into(), false)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_result_is_not_saved_over_a_merge_that_changed_since_the_sheet_opened() {
        let (root, mut library) = library_with_patch("changed");
        let target = library.patch.as_ref().unwrap().target().clone();
        let mut state = loaded_state(&mut library, vec![free_object("lab")], vec![Some(Entry::Object(None))], None);
        let user_dir = library.user_dir.clone();
        library
            .patch
            .as_mut()
            .unwrap()
            .save(&user_dir, None, "common/buildings", "lab", "lab = { cost = 9 }", Vec::new())
            .unwrap();

        let _ = state.update(&mut library, Message::Start);

        assert!(matches!(state.rows[0].state, RowState::Failed(_)));
        assert_eq!(
            library.patch.as_ref().unwrap().get("common/buildings", "lab").unwrap().script,
            "lab = { cost = 9 }"
        );
        assert!(
            snapshot::list(&library.backup_dir, &target).is_empty(),
            "nothing was saved, so nothing was backed up"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nothing_is_saved_once_the_collection_has_changed() {
        let (root, mut library) = library_with_patch("collection");
        let target = library.patch.as_ref().unwrap().target().clone();
        let mut state = loaded_state(&mut library, vec![free_object("lab")], vec![None], None);
        library.collections.active = "Another".into();

        let _ = state.update(&mut library, Message::Start);

        assert!(matches!(state.rows[0].state, RowState::Failed(_)));
        assert!(!library.merged("common/buildings", "lab"));
        assert!(snapshot::list(&library.backup_dir, &target).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nothing_is_saved_when_the_patch_was_not_open_to_check() {
        let (root, mut library) = library_with_patch("closed-patch");
        library.patch = None;
        let mut state = loaded_state(&mut library, vec![free_object("lab")], vec![None], None);
        library.open_patch();

        let _ = state.update(&mut library, Message::Start);

        assert!(matches!(state.rows[0].state, RowState::Failed(_)));
        assert!(!library.merged("common/buildings", "lab"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn closing_a_running_sheet_hides_it_and_the_finished_run_closes_itself() {
        let (root, mut library) = library_with_patch("hidden");
        let mut state = loaded_state(&mut library, vec![ai_object("lab")], vec![None], Some(provider()));
        let _ = state.update(&mut library, Message::Start);

        let (_, events) = state.update(&mut library, Message::Close);
        assert_eq!(events, [Event::Hidden]);
        assert!(state.is_running() && !state.is_visible());

        let run = state.run;
        let (_, events) = state.update(
            &mut library,
            Message::Done(run, 0, Box::new(Finished::Object(Ok(checked("lab = { cost = 2 }"))))),
        );
        assert_eq!(events, [Event::Notice("Merged 1 of 1".into(), false), Event::Closed]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
