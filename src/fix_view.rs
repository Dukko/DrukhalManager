//! Repairs mod files with brace mistakes and lists mods the scan skipped.
//! The fixed copy is saved through the merged patch; the mod is never
//! modified. Like the GTK app, a save takes no backup snapshot: it only
//! replaces that file's entry in the patch.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use drukhal_core::diff::{self, Diff};
use drukhal_core::merge::ai::{self, CancelToken, FixOutcome};
use drukhal_core::merge::file_merge;
use drukhal_core::merge::lint::{self, Damage};
use drukhal_core::merge::patch::Print;
use drukhal_core::merge::scan::Analysis;
use drukhal_core::paradox::script;
use drukhal_core::{merge_dialog, platform};
use iced::futures::SinkExt;
use iced::widget::{button, column, container, mouse_area, opaque, radio, row, scrollable, space, stack, text, text_editor};
use iced::{Background, Border, Color, Element, Fill, Length, Task};

use crate::clausewitz_highlight::{self, ClausewitzHighlighter, ClausewitzSettings};
use crate::code_editor::{self, code_editor};
use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, alpha, c, chip, ghost, icon, icons, pill, surface};
use crate::tool_ui::{banner, card, code_pane, note};

pub type Notice = Option<(String, bool)>;

/// A scanned file the game will misread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub mod_id: String,
    pub mod_name: String,
    pub root: Option<PathBuf>,
    pub file: String,
    pub message: String,
    /// The line the parser failed at; `None` for a file that couldn't be read.
    pub line: Option<usize>,
}

impl Problem {
    /// Brace repair needs a parse error and the mod's folder; a read
    /// failure can't be fixed by changing braces.
    pub fn fixable(&self) -> bool {
        self.line.is_some() && self.root.is_some()
    }

    fn reason(&self) -> String {
        let message = match self.line {
            Some(line) => tf!("line {line}: {message}", line = line, message = self.message.as_str()),
            None => self.message.clone(),
        };
        tf!("{mod_name} · {message}", mod_name = self.mod_name.as_str(), message = message.as_str())
    }
}

/// A mod the scan skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unscanned {
    pub name: String,
    pub reason: String,
    pub root: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// Open the fix for problem `i` (an index into the list shown).
    Fix(usize),
    Loaded(u64, Result<Loaded, String>),
    /// Leave the fix without saving.
    Close,
    EditorAction(text_editor::Action),
    OriginalAction(text_editor::Action),
    /// Ask the AI to restore the nesting of damaged object `i`.
    AiFix(usize),
    /// Ask the AI about every damaged object not yet settled, one after another.
    AiAll,
    AiStream(u64, ai::Progress),
    AiDone(u64, Result<FixOutcome, String>),
    AiStop,
    /// Pick what object `i` gets: 0 keeps the mechanical repair.
    Choose(usize, usize),
    Apply(usize),
    Save,
    OpenFolder(PathBuf),
}

/// What reading and repairing the file produced.
#[derive(Debug, Clone)]
pub struct Loaded {
    category: String,
    text: String,
    repair: Option<lint::Repair>,
}

pub struct State {
    problems: Vec<Problem>,
    unscanned: Vec<Unscanned>,
    fix: Option<Fix>,
    /// The load or AI run whose answer is awaited; see [`next_run`].
    run: u64,
}

static RUNS: AtomicU64 = AtomicU64::new(0);

/// A run number no earlier run, of this or a closed [`State`], ever had.
fn next_run() -> u64 {
    RUNS.fetch_add(1, Ordering::Relaxed) + 1
}

struct Fix {
    problem: usize,
    stage: Stage,
    category: String,
    description: String,
    original_text: String,
    print: Option<Print>,
    original: code_editor::Content,
    fixed: code_editor::Content,
    tints: (Vec<Tint>, Vec<Tint>),
    fixes: Vec<String>,
    objects: Vec<Object>,
    error: Option<String>,
    ai: Option<AiRun>,
    /// Objects still to ask the AI about, next last.
    queue: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    Loading,
    Failed(String),
    /// No mechanical repair exists; the file is edited by hand.
    Manual,
    Repaired,
}

struct Object {
    damage: Damage,
    status: Status,
}

impl Object {
    /// Whether the AI hasn't settled this object yet.
    fn needs_ai(&self) -> bool {
        !matches!(self.status, Status::Fixed | Status::Unchanged(_) | Status::Kept | Status::Review(_))
    }
}

fn is_stale(library: &Library, file: &str) -> bool {
    library.stale.iter().any(|s| s.object.is_none() && s.path == file)
}

fn is_fixed(library: &Library, file: &str) -> bool {
    library.merged_file(file) && !is_stale(library, file)
}

#[derive(Debug, Clone)]
enum Status {
    NotReviewed,
    Fixing,
    Review(Proposal),
    Fixed,
    Unchanged(String),
    Kept,
    Failed(String),
    Stopped,
}

/// What the AI offered for one object, until the user picks.
#[derive(Debug, Clone)]
struct Proposal {
    /// The object as it was in the editor when the AI saw it.
    object: String,
    outcome: FixOutcome,
    chosen: usize,
}

struct AiRun {
    object: usize,
    cancel: CancelToken,
    thinking: String,
    stopping: bool,
}

/// One thing a proposal can put in the object; `script` is `None` for
/// keeping the mechanical repair.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    title: String,
    about: String,
    script: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tint {
    Plain,
    Removed,
    Added,
}

impl Tint {
    fn color(self, p: &Palette) -> Option<Color> {
        match self {
            Self::Plain => None,
            Self::Removed => Some(alpha(p.error, 0.22)),
            Self::Added => Some(alpha(p.success, 0.22)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApplyError {
    /// The object is no longer in the file.
    Missing,
    /// The object was edited after the AI saw it.
    Changed,
}

impl State {
    pub fn open(analysis: &Analysis) -> Self {
        let (problems, unscanned) = collect(analysis);
        Self {
            problems,
            unscanned,
            fix: None,
            run: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.problems.is_empty() && self.unscanned.is_empty()
    }

    /// Whether the fix sheet is open.
    pub fn fixing(&self) -> bool {
        self.fix.is_some()
    }

    /// How many entries of a scan still need attention: skipped mods and
    /// files not yet fixed in the patch (or fixed, but out of date).
    pub fn pending(analysis: &Analysis, library: &Library) -> usize {
        let unfixed = analysis.report.errors.iter().filter(|e| !is_fixed(library, &e.file)).count();
        analysis.report.skipped.len() + unfixed
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Notice) {
        let mut notice = None;
        let task = match message {
            Message::Fix(i) => self.open_fix(i),
            Message::Loaded(run, result) => {
                if run == self.run {
                    self.loaded(result);
                }
                Task::none()
            }
            Message::Close => {
                if let Some(ai) = self.fix.as_ref().and_then(|f| f.ai.as_ref()) {
                    ai.cancel.cancel();
                }
                self.run = next_run();
                self.fix = None;
                Task::none()
            }
            Message::EditorAction(action) => {
                if let Some(fix) = &mut self.fix {
                    let edits = action.is_edit();
                    if !(edits && (fix.ai.is_some() || fix.stage == Stage::Loading)) {
                        fix.fixed.perform(action);
                        if edits {
                            fix.refresh();
                        }
                    }
                }
                Task::none()
            }
            Message::OriginalAction(action) => {
                if let Some(fix) = &mut self.fix
                    && !action.is_edit()
                {
                    fix.original.perform(action);
                }
                Task::none()
            }
            Message::AiFix(i) => self.ai_fix(i, library),
            Message::AiAll => {
                if let Some(fix) = self.fix.as_mut().filter(|f| f.ai.is_none() && f.stage == Stage::Repaired) {
                    fix.queue = fix.objects.iter().enumerate().filter(|(_, o)| o.needs_ai()).map(|(i, _)| i).rev().collect();
                }
                self.ai_next(library)
            }
            Message::AiStream(run, progress) => {
                if run == self.run
                    && let Some(ai) = self.fix.as_mut().and_then(|f| f.ai.as_mut())
                {
                    push_thinking(&mut ai.thinking, progress);
                }
                Task::none()
            }
            Message::AiDone(run, result) => {
                if run == self.run {
                    self.ai_done(result);
                    self.ai_next(library)
                } else {
                    Task::none()
                }
            }
            Message::AiStop => {
                if let Some(fix) = &mut self.fix {
                    fix.queue.clear();
                    if let Some(ai) = fix.ai.as_mut() {
                        ai.cancel.cancel();
                        ai.stopping = true;
                    }
                }
                Task::none()
            }
            Message::Choose(i, choice) => {
                if let Some(Status::Review(proposal)) = self.fix.as_mut().and_then(|f| f.objects.get_mut(i)).map(|o| &mut o.status)
                    && choice < choices(&proposal.outcome).len()
                {
                    proposal.chosen = choice;
                }
                Task::none()
            }
            Message::Apply(i) => {
                if let Some(fix) = &mut self.fix {
                    fix.apply(i);
                }
                Task::none()
            }
            Message::Save => {
                notice = self.save(library);
                Task::none()
            }
            Message::OpenFolder(path) => {
                if let Err(e) = platform::open(&path.to_string_lossy()) {
                    notice = Some((
                        tf!("Could not open {path}: {error}", path = path.display().to_string(), error = e.to_string()),
                        true,
                    ));
                }
                Task::none()
            }
        };
        (task, notice)
    }

    fn open_fix(&mut self, i: usize) -> Task<Message> {
        let Some(problem) = self.problems.get(i).filter(|p| p.fixable()) else {
            return Task::none();
        };
        let Some(root) = problem.root.clone() else { return Task::none() };
        let file = problem.file.clone();
        self.run = next_run();
        self.fix = Some(Fix::loading(i));
        let run = self.run;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || load(&root, &file))
                    .await
                    .unwrap_or_else(|_| Err(t!("The fix failed")))
            },
            move |result| Message::Loaded(run, result),
        )
    }

    fn loaded(&mut self, result: Result<Loaded, String>) {
        let Some(fix) = &mut self.fix else { return };
        let Some(problem) = self.problems.get(fix.problem) else { return };
        match result {
            Err(e) => fix.stage = Stage::Failed(e),
            Ok(loaded) => {
                fix.print = Some(Print::new(&problem.mod_id, &problem.mod_name, &problem.file, &loaded.text));
                fix.category = loaded.category;
                fix.original = code_editor::Content::with_text(&loaded.text);
                match loaded.repair {
                    None => {
                        fix.description = t!("This can't be repaired automatically. Fix it by hand below; the file is checked before saving.");
                        fix.fixed = code_editor::Content::with_text(&loaded.text);
                        fix.stage = Stage::Manual;
                    }
                    Some(repair) => {
                        fix.description = repair_summary(repair.damaged.len());
                        fix.fixed = code_editor::Content::with_text(&repair.text);
                        fix.fixes = repair.fixes;
                        fix.objects = repair
                            .damaged
                            .into_iter()
                            .map(|damage| Object {
                                damage,
                                status: Status::NotReviewed,
                            })
                            .collect();
                        fix.stage = Stage::Repaired;
                    }
                }
                fix.original_text = loaded.text;
                fix.refresh();
            }
        }
    }

    /// Asks the configured AI provider to restore damaged object `i`, off
    /// the UI thread, streaming its reasoning back.
    fn ai_fix(&mut self, i: usize, library: &Library) -> Task<Message> {
        let Some(fix) = &mut self.fix else { return Task::none() };
        let Some(mod_name) = self.problems.get(fix.problem).map(|p| p.mod_name.clone()) else {
            return Task::none();
        };
        if fix.ai.is_some() || fix.stage != Stage::Repaired {
            return Task::none();
        }
        let Some(object) = fix.objects.get_mut(i) else { return Task::none() };
        let damage = object.damage.clone();
        let text = fix.fixed.text();
        let Some(range) = lint::object_span(&fix.category, &damage.key, &text) else {
            object.status = Status::Failed(t!("Not found in the file"));
            return Task::none();
        };
        object.status = Status::Fixing;
        let current = text[range].to_owned();
        let category = fix.category.clone();
        let cancel = CancelToken::new();
        fix.ai = Some(AiRun {
            object: i,
            cancel: cancel.clone(),
            thinking: String::new(),
            stopping: false,
        });
        fix.error = None;
        self.run = next_run();
        let run = self.run;
        let settings = library.settings.clone();
        // The blocking job sends each piece of reasoning down a plain
        // channel; the stream drains it onto the UI without blocking a frame.
        let (tx, rx) = std::sync::mpsc::channel::<ai::Progress>();
        Task::stream(iced::stream::channel(
            32,
            move |mut out: iced::futures::channel::mpsc::Sender<Message>| async move {
                let job = tokio::task::spawn_blocking(move || {
                    // The key lives in the system keyring; reading it can block.
                    let settings = settings.with_keyring().settings;
                    let provider = settings.ready_provider().ok_or_else(|| t!("Set up an AI provider in the settings first"))?;
                    ai::set_instructions(&settings.ai_instructions);
                    let validate = |candidate: &str| merge_dialog::validate(&category, &damage.key, candidate);
                    ai::fix_checked(&provider, &category, &damage, &current, &mod_name, &validate, Some(&cancel), &mut |p| {
                        let _ = tx.send(p);
                    })
                });
                loop {
                    while let Ok(progress) = rx.try_recv() {
                        let _ = out.send(Message::AiStream(run, progress)).await;
                    }
                    if job.is_finished() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
                while let Ok(progress) = rx.try_recv() {
                    let _ = out.send(Message::AiStream(run, progress)).await;
                }
                let result = job.await.unwrap_or_else(|_| Err(t!("The fix failed")));
                let _ = out.send(Message::AiDone(run, result)).await;
            },
        ))
    }

    /// Starts the next queued object, if any; failures don't stop the batch.
    fn ai_next(&mut self, library: &Library) -> Task<Message> {
        loop {
            let Some(fix) = self.fix.as_mut().filter(|f| f.ai.is_none()) else {
                return Task::none();
            };
            let Some(next) = fix.queue.pop() else { return Task::none() };
            let task = self.ai_fix(next, library);
            if self.fix.as_ref().is_some_and(|f| f.ai.is_some()) {
                return task;
            }
        }
    }

    fn ai_done(&mut self, result: Result<FixOutcome, String>) {
        let Some(fix) = &mut self.fix else { return };
        let Some(run) = fix.ai.take() else { return };
        let Some(object) = fix.objects.get_mut(run.object) else { return };
        if run.stopping {
            object.status = Status::Stopped;
            return;
        }
        object.status = match result {
            Err(e) => Status::Failed(e),
            Ok(FixOutcome::Unchanged { notes }) => Status::Unchanged(if notes.is_empty() { t!("The AI found nothing to change") } else { notes }),
            Ok(outcome) => {
                let object_text = lint::object_span(&fix.category, &object.damage.key, &fix.fixed.text()).map(|r| fix.fixed.text()[r].to_owned());
                match object_text {
                    Some(object) => Status::Review(Proposal {
                        chosen: default_choice(&outcome),
                        outcome,
                        object,
                    }),
                    None => Status::Failed(t!("Not found in the file")),
                }
            }
        };
    }

    fn save(&mut self, library: &mut Library) -> Notice {
        let Some(fix) = &mut self.fix else { return None };
        if fix.ai.is_some() || !matches!(fix.stage, Stage::Repaired | Stage::Manual) {
            return None;
        }
        let problem = self.problems.get(fix.problem)?;
        let text = fix.fixed.text();
        if let Err(e) = script::parse(&text) {
            fix.error = Some(tf!("The file still has a syntax error at {error}", error = e.to_string()));
            return None;
        }
        let prints: Vec<Print> = fix.print.iter().cloned().collect();
        match library.save_file_merge(&problem.file, text.as_bytes(), prints) {
            Ok(message) => {
                self.fix = None;
                Some((message, false))
            }
            Err(e) => {
                fix.error = Some(e);
                None
            }
        }
    }

    /// The list, as a page.
    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let head = column![
            text(t!("Problems")).size(20),
            text(t!("Files the game will misread, and mods that couldn't be scanned"))
                .size(12)
                .color(c(p.muted)),
        ]
        .spacing(2);
        let mut list = column![].spacing(6);
        for unscanned in &self.unscanned {
            let mut line = row![
                icon(icons::WARNING, 20, p.error),
                column![
                    text(unscanned.name.as_str()).size(14),
                    text(unscanned.reason.as_str()).size(12).color(c(p.muted))
                ]
                .spacing(3)
                .width(Fill),
            ]
            .spacing(12)
            .align_y(iced::Center);
            if let Some(root) = &unscanned.root {
                line = line.push(
                    button(text(t!("Open Folder")).size(13))
                        .padding([8, 14])
                        .on_press(Message::OpenFolder(root.clone()))
                        .style(move |_, s| ghost(p.accent, s)),
                );
            }
            list = list.push(card(p, line.into()));
        }
        for (i, problem) in self.problems.iter().enumerate() {
            let merged = library.merged_file(&problem.file);
            let stale = is_stale(library, &problem.file);
            let mut line = row![
                icon(icons::WARNING, 20, p.warning),
                column![
                    text(problem.file.as_str()).font(MONO).size(13),
                    text(problem.reason()).size(12).color(c(p.muted))
                ]
                .spacing(3)
                .width(Fill),
            ]
            .spacing(12)
            .align_y(iced::Center);
            if problem.fixable() {
                if merged {
                    line = line.push(icon(icons::OK, 18, p.success));
                }
                let label = match (stale, merged) {
                    (true, _) => t!("Fix Again…"),
                    (false, true) => t!("Edit Fix…"),
                    (false, false) => t!("Fix…"),
                };
                line = line.push(
                    button(text(label).size(13))
                        .padding([8, 14])
                        .on_press(Message::Fix(i))
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                );
            }
            list = list.push(card(p, line.into()));
        }
        container(
            column![
                head,
                banner(p, t!("The game keeps reading after a missing or extra }, but everything after it gets nested inside the broken object and stops working. Fix… repairs the braces, and the fixed copy is saved through the merged patch, so the mod itself is never modified."), p.accent),
                scrollable(list).height(Fill),
            ]
            .spacing(14),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| surface(p.container_low, p.on_window, 28.0))
        .into()
    }

    /// The fix, over the page. `None` while no fix is open.
    pub fn overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let fix = self.fix.as_ref()?;
        let problem = self.problems.get(fix.problem)?;
        let file_name = problem.file.rsplit_once('/').map_or(problem.file.as_str(), |(_, f)| f);
        let ready = matches!(fix.stage, Stage::Repaired | Stage::Manual) && fix.ai.is_none();
        let save = button(text(t!("Save to Patch")).size(14))
            .padding([10, 18])
            .on_press_maybe(ready.then_some(Message::Save))
            .style(move |_, s| pill(p.accent, p.on_accent, s));
        let close = button(text(t!("Close")).size(14))
            .padding([10, 18])
            .on_press(Message::Close)
            .style(move |_, s| ghost(p.on_window, s));
        let waiting = fix.objects.iter().filter(|o| o.needs_ai()).count();
        let ai: Element<'a, Message> = if fix.ai.is_some() {
            button(text(t!("Stop")).size(14))
                .padding([10, 18])
                .on_press(Message::AiStop)
                .style(move |_, s| ghost(p.error, s))
                .into()
        } else if waiting > 0 && fix.stage == Stage::Repaired {
            let label = tnf!("Fix {count} Object with AI", "Fix {count} Objects with AI", count = waiting);
            button(text(label).size(14))
                .padding([10, 18])
                .on_press(Message::AiAll)
                .style(move |_, s| pill(p.accent, p.on_accent, s))
                .into()
        } else {
            space().into()
        };
        let title = row![
            column![
                text(tf!("Fix {file}", file = file_name)).size(22),
                text(problem.mod_name.as_str()).size(12).color(c(p.muted))
            ]
            .spacing(2)
            .width(Fill),
            close,
            ai,
            save,
        ]
        .spacing(8)
        .align_y(iced::Center);

        let mut top = column![note(p, problem.reason(), p.warning)].spacing(10);
        match &fix.stage {
            Stage::Loading => top = top.push(text(t!("Repairing…")).size(13).color(c(p.muted))),
            Stage::Failed(e) => top = top.push(note(p, e.clone(), p.error)),
            Stage::Manual | Stage::Repaired => {
                top = top.push(text(fix.description.as_str()).size(13).color(c(p.muted)));
                for fixed in &fix.fixes {
                    top = top.push(text(format!("•  {fixed}")).size(13));
                }
                for (i, object) in fix.objects.iter().enumerate() {
                    top = top.push(self.object_row(p, fix, i, object));
                }
            }
        }
        if let Some(error) = &fix.error {
            top = top.push(note(p, error.clone(), p.error));
        }

        let panes = row![
            editor_pane(p, t!("Before"), t!("The mod's copy"), &fix.original, &fix.tints.0, Message::OriginalAction),
            editor_pane(
                p,
                t!("Fixed File"),
                t!("Review and edit before saving. It replaces the mod's copy through the merged patch."),
                &fix.fixed,
                &fix.tints.1,
                Message::EditorAction
            ),
        ]
        .spacing(12);
        let body = column![scrollable(top).height(Length::FillPortion(2)), container(panes).height(Length::FillPortion(3))].spacing(12);
        Some(sheet(p, column![title, body].spacing(14).into()))
    }

    fn object_row<'a>(&'a self, p: &'a Palette, fix: &'a Fix, i: usize, object: &'a Object) -> Element<'a, Message> {
        let (label, tone) = status_label(&object.status, p);
        let running = fix.ai.as_ref().map(|a| a.object);
        let action: Element<'a, Message> = match &object.status {
            Status::Fixing if running == Some(i) => button(text(t!("Stop")).size(13))
                .padding([8, 14])
                .on_press(Message::AiStop)
                .style(move |_, s| ghost(p.error, s))
                .into(),
            Status::NotReviewed | Status::Failed(_) | Status::Stopped | Status::Kept => {
                let label = if matches!(object.status, Status::NotReviewed) {
                    t!("Fix with AI")
                } else {
                    t!("Retry")
                };
                button(text(label).size(13))
                    .padding([8, 14])
                    .on_press_maybe(fix.ai.is_none().then_some(Message::AiFix(i)))
                    .style(move |_, s| pill(p.accent, p.on_accent, s))
                    .into()
            }
            _ => space().into(),
        };
        let subtitle = match &object.status {
            Status::Failed(e) | Status::Unchanged(e) => e.clone(),
            Status::Review(proposal) => outcome_notes(&proposal.outcome),
            _ => t!("Braces changed; check its nesting"),
        };
        let mut body = column![
            row![
                icon(icons::WARNING, 18, p.warning),
                column![text(object.damage.key.as_str()).font(MONO).size(13), text(subtitle).size(12).color(c(p.muted))]
                    .spacing(3)
                    .width(Fill),
                chip(label, tone),
                action,
            ]
            .spacing(12)
            .align_y(iced::Center),
        ]
        .spacing(8);
        if let (Some(ai), Status::Fixing) = (&fix.ai, &object.status)
            && ai.object == i
        {
            let thinking = tail(&ai.thinking, 3, 360);
            if !thinking.is_empty() {
                body = body.push(text(thinking).size(12).color(c(p.muted)));
            }
        }
        if let Status::Review(proposal) = &object.status {
            body = body.push(review_panel(p, i, proposal, fix.ai.is_none()));
        }
        card(p, body.into())
    }
}

impl Fix {
    fn loading(problem: usize) -> Self {
        Self {
            problem,
            stage: Stage::Loading,
            category: String::new(),
            description: String::new(),
            original_text: String::new(),
            print: None,
            original: code_editor::Content::new(),
            fixed: code_editor::Content::new(),
            tints: (Vec::new(), Vec::new()),
            fixes: Vec::new(),
            objects: Vec::new(),
            error: None,
            ai: None,
            queue: Vec::new(),
        }
    }

    /// Recomputes which lines differ between the mod's copy and the fixed one.
    fn refresh(&mut self) {
        let diff = diff::lines(&self.original_text, &self.fixed.text(), false);
        self.tints = (tints(&diff, self.original.line_count(), false), tints(&diff, self.fixed.line_count(), true));
    }

    /// Puts the chosen version of object `i` into the editor.
    fn apply(&mut self, i: usize) {
        let Some(Status::Review(proposal)) = self.objects.get(i).map(|o| o.status.clone()) else {
            return;
        };
        let script = choices(&proposal.outcome).into_iter().nth(proposal.chosen).and_then(|c| c.script);
        let key = self.objects[i].damage.key.clone();
        let status = match script {
            None => Status::Kept,
            Some(script) => match apply_script(&self.category, &key, &self.fixed.text(), &proposal.object, &script) {
                Ok(text) => {
                    self.fixed = code_editor::Content::with_text(&text);
                    self.refresh();
                    Status::Fixed
                }
                Err(ApplyError::Changed) => Status::Failed(t!("The object changed after this fix was made. Use Retry so the AI sees the current text.")),
                Err(ApplyError::Missing) => Status::Failed(t!("Not found in the file")),
            },
        };
        self.objects[i].status = status;
    }
}

fn load(root: &Path, file: &str) -> Result<Loaded, String> {
    let bytes = std::fs::read(root.join(file)).map_err(|e| tf!("Could not read {file}: {error}", file = file, error = e.to_string()))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let category = file_merge::category(file);
    let repair = lint::repair(&category, &text);
    Ok(Loaded { category, text, repair })
}

/// The problems and unscanned mods of a scan.
fn collect(analysis: &Analysis) -> (Vec<Problem>, Vec<Unscanned>) {
    let unscanned = analysis
        .report
        .skipped
        .iter()
        .map(|(position, reason)| Unscanned {
            name: analysis.name(*position).to_owned(),
            reason: reason.clone(),
            root: analysis.roots.get(*position).cloned().flatten(),
        })
        .collect();
    let problems = analysis
        .report
        .errors
        .iter()
        .map(|e| Problem {
            mod_id: analysis.ids.get(e.mod_position).cloned().unwrap_or_default(),
            mod_name: analysis.name(e.mod_position).to_owned(),
            root: analysis.roots.get(e.mod_position).cloned().flatten(),
            file: e.file.clone(),
            message: e.message.clone(),
            line: e.line,
        })
        .collect();
    (problems, unscanned)
}

fn repair_summary(damaged: usize) -> String {
    if damaged == 0 {
        t!("Braces were fixed unambiguously so the file parses cleanly. Review and save to the merged patch.")
    } else {
        tnf!(
            "Braces were fixed so the file parses and every object is separate again. {count} object may still be nested wrongly inside.",
            "Braces were fixed so the file parses and every object is separate again. {count} objects may still be nested wrongly inside.",
            count = damaged
        )
    }
}

fn outcome_notes(outcome: &FixOutcome) -> String {
    match outcome {
        FixOutcome::Unchanged { notes } | FixOutcome::Options { notes, .. } | FixOutcome::Fixed { notes, .. } => notes.clone(),
    }
}

/// What each choice in a review puts in the object, keeping the mechanical
/// repair first.
fn choices(outcome: &FixOutcome) -> Vec<Choice> {
    let mut choices = vec![Choice {
        title: t!("Keep original"),
        about: t!("Leave the object as the mechanical repair made it"),
        script: None,
    }];
    match outcome {
        FixOutcome::Fixed {
            script,
            notes,
            removed,
            shrank,
        } => {
            let mut about = notes.clone();
            if !removed.is_empty() {
                about = format!("{about}\n{}", tf!("Removes: {lines}", lines = removed.join(" | ")));
            }
            if *shrank {
                about = format!("{about}\n{}", t!("The result is shorter and the AI didn't say what it dropped"));
            }
            choices.push(Choice {
                title: t!("Apply the fix"),
                about: about.trim().to_owned(),
                script: Some(script.clone()),
            });
        }
        FixOutcome::Options { options, .. } => {
            for (n, option) in options.iter().enumerate() {
                choices.push(Choice {
                    title: tf!("Option {number}", number = n + 1),
                    about: option.notes.clone(),
                    script: Some(option.script.clone()),
                });
            }
        }
        FixOutcome::Unchanged { .. } => {}
    }
    choices
}

/// What the chosen choice puts in the object; the object as it is for keeping
/// the repair.
fn chosen_script(proposal: &Proposal) -> &str {
    match (&proposal.outcome, proposal.chosen) {
        (FixOutcome::Fixed { script, .. }, 1) => script,
        (FixOutcome::Options { options, .. }, n) if n >= 1 => options.get(n - 1).map_or(proposal.object.as_str(), |option| option.script.as_str()),
        _ => &proposal.object,
    }
}

/// Which choice starts selected: the fix, unless it dropped lines without
/// saying so.
fn default_choice(outcome: &FixOutcome) -> usize {
    if matches!(outcome, FixOutcome::Fixed { shrank: true, .. }) { 0 } else { 1 }
}

/// `text` with the object `key` replaced by `script`, provided the object
/// still reads `seen`, the text the AI was shown.
fn apply_script(category: &str, key: &str, text: &str, seen: &str, script: &str) -> Result<String, ApplyError> {
    let current = lint::object_span(category, key, text).map(|range| &text[range]);
    if current != Some(seen) {
        return Err(if current.is_some() { ApplyError::Changed } else { ApplyError::Missing });
    }
    lint::replace_object(category, key, text, script).ok_or(ApplyError::Missing)
}

/// One tint per line of a pane: `right` is the diff's second text.
fn tints(diff: &Diff, lines: usize, right: bool) -> Vec<Tint> {
    let mut out = vec![Tint::Plain; lines];
    for hunk in &diff.hunks {
        let range = if right { &hunk.right } else { &hunk.left };
        for line in range.clone().filter(|&line| line < lines) {
            out[line] = if right { Tint::Added } else { Tint::Removed };
        }
    }
    out
}

/// Folds a streamed piece of reasoning in, keeping the last 100 000 bytes.
fn push_thinking(thinking: &mut String, progress: ai::Progress) {
    if let ai::Progress::Thinking(text) = progress {
        thinking.push_str(&text);
        if thinking.len() > 200_000 {
            let from = thinking.len() - 100_000;
            let at = (from..).find(|&i| thinking.is_char_boundary(i)).unwrap_or(from);
            thinking.drain(..at);
        }
    }
}

/// The last `lines` non-empty lines of `text`, cut to the last `max` characters.
fn tail(text: &str, lines: usize, max: usize) -> String {
    let mut last: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).rev().take(lines).collect();
    last.reverse();
    let joined = last.join("\n");
    match joined.char_indices().rev().nth(max) {
        Some((at, ch)) => format!("…{}", &joined[at + ch.len_utf8()..]),
        None => joined,
    }
}

fn status_label(status: &Status, p: &Palette) -> (String, crate::palette::Rgb) {
    match status {
        Status::NotReviewed => (t!("Not reviewed"), p.muted),
        Status::Fixing => (t!("Fixing…"), p.accent),
        Status::Review(_) => (t!("Review below"), p.warning),
        Status::Fixed => (t!("Fixed"), p.success),
        Status::Unchanged(_) => (t!("Unchanged"), p.success),
        Status::Kept => (t!("Kept original"), p.muted),
        Status::Failed(_) => (t!("Not fixed; check it by hand"), p.error),
        Status::Stopped => (t!("Stopped"), p.muted),
    }
}

/// What the AI proposes for one object: the choices, the object before and
/// after, and the buttons.
fn review_panel<'a>(p: &'a Palette, i: usize, proposal: &'a Proposal, idle: bool) -> Element<'a, Message> {
    let options = choices(&proposal.outcome);
    let mut picks = column![].spacing(6);
    for (n, choice) in options.iter().enumerate() {
        picks = picks.push(
            column![
                radio(choice.title.clone(), n, Some(proposal.chosen), move |n| Message::Choose(i, n))
                    .size(16)
                    .text_size(13),
                text(choice.about.clone()).size(12).color(c(p.muted)),
            ]
            .spacing(2),
        );
    }
    let panes = row![
        code_pane(p, t!("Before"), t!("The object now"), &proposal.object, Fill),
        code_pane(p, t!("After"), String::new(), chosen_script(proposal), Fill),
    ]
    .spacing(12);
    let apply_label = if options.get(proposal.chosen).is_some_and(|choice| choice.script.is_some()) {
        t!("Apply")
    } else {
        t!("Keep original")
    };
    let buttons = row![
        space().width(Fill),
        button(text(t!("Retry")).size(13))
            .padding([8, 14])
            .on_press_maybe(idle.then_some(Message::AiFix(i)))
            .style(move |_, s| ghost(p.on_window, s)),
        button(text(apply_label).size(13))
            .padding([8, 14])
            .on_press(Message::Apply(i))
            .style(move |_, s| pill(p.accent, p.on_accent, s)),
    ]
    .spacing(8);
    column![picks, container(panes).height(220), buttons].spacing(10).into()
}

fn editor_pane<'a>(
    p: &'a Palette,
    title: String,
    subtitle: String,
    content: &'a code_editor::Content,
    lines: &[Tint],
    on_action: impl Fn(text_editor::Action) -> Message + 'a,
) -> Element<'a, Message> {
    let editor = code_editor(content)
        .on_action(on_action)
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
        .line_backgrounds(lines.iter().map(|tint| tint.color(p)).collect())
        .highlight_with::<ClausewitzHighlighter>(ClausewitzSettings::from_palette(p), clausewitz_highlight::format);
    column![
        column![text(title).size(14), text(subtitle).size(11).color(c(p.muted))].spacing(2),
        container(editor).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 20.0)),
    ]
    .spacing(10)
    .width(Length::FillPortion(1))
    .into()
}

/// A sheet over the page that blocks what is under it; closed only by its
/// own Close button, so unsaved edits aren't lost to a stray click.
fn sheet<'a>(p: &'a Palette, content: Element<'a, Message>) -> Element<'a, Message> {
    let card = container(content)
        .padding(22)
        .width(Fill)
        .height(Fill)
        .style(move |_| surface(p.container_high, p.on_window, 28.0));
    let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
        background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
        ..Default::default()
    }));
    stack![opaque(scrim), container(opaque(card)).padding(32).width(Fill).height(Fill)].into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATEGORY: &str = "common/scripted_triggers";
    const TEXT: &str = "my_trigger = {\n\talways = yes\n}\n";

    #[test]
    fn applying_replaces_the_object_the_ai_saw() {
        let object = "my_trigger = {\n\talways = yes\n}";
        let fixed = apply_script(CATEGORY, "my_trigger", TEXT, object, "my_trigger = {\n\talways = no\n}");
        assert_eq!(fixed, Ok("my_trigger = {\n\talways = no\n}\n".to_owned()));
    }

    #[test]
    fn applying_refuses_an_object_edited_since_the_ai_saw_it() {
        let seen = "my_trigger = {\n\talways = no\n}";
        let result = apply_script(CATEGORY, "my_trigger", TEXT, seen, "my_trigger = {\n}");
        assert_eq!(result, Err(ApplyError::Changed));
    }

    #[test]
    fn applying_reports_an_object_that_left_the_file() {
        let result = apply_script(CATEGORY, "gone_trigger", TEXT, "gone_trigger = {\n}", "gone_trigger = {\n}");
        assert_eq!(result, Err(ApplyError::Missing));
    }
}
