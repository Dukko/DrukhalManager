//! Merging one file's copies from several mods: the file is split into
//! objects, objects only one mod changes are kept as they are, and the AI is
//! asked only where the copies really disagree. Each conflicting object can
//! also be settled by choosing a mod's version. A file that doesn't split
//! into objects is merged as one text instead. The result is edited here and
//! saved into the merged patch at the file's own path.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use drukhal_core::merge::ai::{self, CancelToken, Checked, MergeContext, Progress, Provider};
use drukhal_core::merge::conflicts;
use drukhal_core::merge::file_merge::{self, Plan, StagedScripts, Status as Piece};
use drukhal_core::merge::inline_scripts::{self, ScriptRoot};
use drukhal_core::merge::patch::{FileMerge, Print};
use drukhal_core::merge::scan::Analysis;
use drukhal_core::merge::source::Source;
use drukhal_core::merge_dialog::{self, FileLoad, WholeFile};
use drukhal_core::settings::Settings;
use iced::widget::{button, column, container, row, scrollable, space, text, text_editor, tooltip};
use iced::{Background, Border, Element, Fill, Length, Task};

use crate::clausewitz_highlight::{self, ClausewitzHighlighter, ClausewitzSettings};
use crate::code_editor::{self, code_editor};
use crate::library::Library;
use crate::merge_all_view::{describe, patch_context, push_thinking, tail};
use crate::palette::Palette;
use crate::style::{MONO, alpha, c, ghost, icon, icons, pill, surface};
use crate::tool_ui::banner;

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(u64, Box<Loaded>),
    Edit(text_editor::Action),
    /// Settle conflicting object `.0` with the version of source `.1`.
    Pick(usize, usize),
    /// Put a whole copy in the editor: a mod's, or the base game's for `None`.
    UseAsBase(Option<usize>),
    MergeAi,
    Stop,
    Stream(u64, Progress),
    Done(u64, Box<Finished>),
    ToggleToolMenu,
    /// Merge the editor's text with the copy of the mod at this position in
    /// the file's origins, in the external merge tool.
    MergeTool(usize),
    ToolDone(u64, String, Result<Option<String>, String>),
    Save,
    Close,
}

/// What the host has to do after an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Drop the state: the sheet was closed.
    Closed,
    /// Drop the state and open the AI settings: a merge needs a provider.
    SetUpAi,
    /// Drop the state: the file was saved, with what to tell the player.
    Saved(String),
}

static RUNS: AtomicU64 = AtomicU64::new(0);

/// A run number no earlier run, of this or a closed [`State`], ever had.
fn next_run() -> u64 {
    RUNS.fetch_add(1, Ordering::Relaxed) + 1
}

/// What loading needs besides the file itself.
struct Shared {
    roots: Vec<ScriptRoot>,
    game_dir: Option<PathBuf>,
    game_version: Option<String>,
    replace_path_mods: Vec<String>,
}

/// One conflicting object of the file.
#[derive(Debug, Clone)]
struct Conflict {
    /// Its position among the plan's items.
    item: usize,
    ctx: MergeContext,
    vanilla: Option<Source>,
    sources: Vec<Source>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mark {
    Idle,
    Merging,
    Merged,
    Failed(String),
    Stopped,
}

#[derive(Debug, Clone)]
struct Slot {
    mark: Mark,
    /// Whose version is in use, while one is.
    chosen: Option<usize>,
}

/// A file split into objects.
#[derive(Debug, Clone)]
struct Objects {
    plan: Plan,
    conflicts: Vec<Conflict>,
    slots: Vec<Slot>,
    /// Conflicts the run still has to merge.
    queue: VecDeque<usize>,
    failures: usize,
}

impl Objects {
    fn unresolved(&self) -> usize {
        self.conflicts.iter().filter(|c| !self.plan.items[c.item].resolved).count()
    }
}

/// A file merged as one text.
#[derive(Debug, Clone)]
struct Whole {
    file: WholeFile,
    ctx: MergeContext,
    initial: String,
    merged: bool,
}

#[derive(Debug, Clone)]
enum Body {
    Loading,
    Failed(String),
    Objects(Box<Objects>),
    Whole(Box<Whole>),
}

/// The file's copies, read and planned.
#[derive(Debug, Clone)]
pub struct Loaded {
    body: Body,
    prints: Vec<Print>,
    provider: Option<Provider>,
}

/// How a background merge ended.
#[derive(Debug, Clone)]
pub enum Finished {
    /// Conflict `.0` of an object-by-object file.
    Object(usize, Result<Checked, String>),
    Whole(Result<Checked, String>),
    Crashed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Busy {
    Ai,
    Tool,
}

pub struct State {
    run: u64,
    path: String,
    origins: Vec<(String, String, PathBuf)>,
    body: Body,
    provider: Option<Provider>,
    prints: Vec<Print>,
    editor: code_editor::Content,
    /// Inline scripts the AI merged along with objects, saved with the file.
    staged: StagedScripts,
    busy: Option<Busy>,
    /// Whether the AI has been asked since the sheet opened.
    ran: bool,
    /// Stop was pressed: no further object starts and the one being merged
    /// finishes; a whole-file merge is cancelled.
    stopping: bool,
    /// Cancels a whole-file merge on Stop, and every merge on Close.
    stop: CancelToken,
    thinking: String,
    note: Option<(String, bool)>,
    tool_menu: bool,
    /// What the patch held for the file when the sheet opened; `None` when
    /// the patch wasn't open to look in.
    baseline: Option<Option<FileMerge>>,
    /// The collection and patch folder the sheet opened on; nothing is saved
    /// once either has changed.
    context: Option<(String, PathBuf)>,
}

impl State {
    /// Opens the merge of the overridden file `file`, an index into the
    /// scan's report, and starts reading every copy. `None` when the scan
    /// no longer has it or it isn't a text file that can be merged.
    pub fn open(analysis: &Arc<Analysis>, library: &Library, file: usize) -> Option<(Self, Task<Message>)> {
        let conflict = analysis.report.files.get(file)?;
        let path = conflict.path.clone();
        if !file_merge::mergeable(&path) {
            return None;
        }
        let origins: Vec<(String, String, PathBuf)> = conflict
            .mods
            .iter()
            .filter_map(|&m| Some((analysis.ids.get(m)?.clone(), analysis.names.get(m)?.clone(), analysis.roots.get(m)?.clone()?)))
            .collect();
        let folder = path.rsplit_once('/').map_or(String::new(), |(folder, _)| folder.to_owned());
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
            replace_path_mods: analysis
                .report
                .replace_path_mods(&folder)
                .into_iter()
                .filter_map(|p| analysis.names.get(p).cloned())
                .collect(),
        };
        let baseline = library.patch.as_ref().map(|patch| patch.get_file(&path).cloned());
        let saved = library.patch.as_ref().and_then(|patch| patch.read_file(&path).ok());
        let state = Self::new(path.clone(), origins.clone(), baseline, patch_context(library));
        let run = state.run;
        let settings = library.settings.clone();
        let task = Task::perform(
            async move { tokio::task::spawn_blocking(move || load(&path, &origins, &shared, saved, settings)).await.ok() },
            move |loaded| Message::Loaded(run, Box::new(loaded.unwrap_or_else(Loaded::crashed))),
        );
        Some((state, task))
    }

    fn new(path: String, origins: Vec<(String, String, PathBuf)>, baseline: Option<Option<FileMerge>>, context: Option<(String, PathBuf)>) -> Self {
        let merged_before = matches!(baseline, Some(Some(_)));
        Self {
            run: next_run(),
            path,
            origins,
            body: Body::Loading,
            provider: None,
            prints: Vec::new(),
            editor: code_editor::Content::new(),
            staged: StagedScripts::default(),
            busy: None,
            ran: false,
            stopping: false,
            stop: CancelToken::new(),
            thinking: String::new(),
            note: merged_before.then(|| (t!("This file was merged before. Saving replaces that merge with this one."), false)),
            tool_menu: false,
            baseline,
            context,
        }
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Vec<Event>) {
        let mut events = Vec::new();
        let task = match message {
            Message::Loaded(run, loaded) if run == self.run && matches!(self.body, Body::Loading) => {
                let Loaded { body, prints, provider } = *loaded;
                self.prints = prints;
                self.provider = provider;
                match &body {
                    Body::Failed(problem) => self.note = Some((problem.clone(), true)),
                    Body::Objects(objects) => self.editor = code_editor::Content::with_text(&objects.plan.render()),
                    Body::Whole(whole) => self.editor = code_editor::Content::with_text(&whole.initial),
                    Body::Loading => {}
                }
                self.body = body;
                Task::none()
            }
            Message::Edit(action) => {
                if self.can_edit() || !action.is_edit() {
                    self.editor.perform(action);
                }
                Task::none()
            }
            Message::Pick(conflict, source) => {
                self.pick(conflict, source);
                Task::none()
            }
            Message::UseAsBase(copy) => {
                self.use_as_base(copy);
                Task::none()
            }
            Message::MergeAi => self.start_ai(&mut events),
            Message::Stop => {
                if self.busy == Some(Busy::Ai) && !self.stopping {
                    self.stopping = true;
                    match &mut self.body {
                        Body::Objects(objects) => {
                            for n in objects.queue.drain(..) {
                                objects.slots[n].mark = Mark::Stopped;
                            }
                        }
                        _ => self.stop.cancel(),
                    }
                }
                Task::none()
            }
            Message::Stream(run, Progress::Thinking(piece)) if run == self.run => {
                push_thinking(&mut self.thinking, &piece);
                Task::none()
            }
            Message::Done(run, finished) if run == self.run && self.busy == Some(Busy::Ai) => self.finished(*finished),
            Message::ToggleToolMenu => {
                if self.can_edit() {
                    self.tool_menu = !self.tool_menu;
                }
                Task::none()
            }
            Message::MergeTool(copy) => self.start_tool(library, copy),
            Message::ToolDone(run, tool, result) if run == self.run && self.busy == Some(Busy::Tool) => {
                self.busy = None;
                self.note = Some(match result {
                    Ok(Some(merged)) => {
                        self.editor = code_editor::Content::with_text(&merged);
                        (t!("The merge tool's result is below. Review it, then save it to the patch."), false)
                    }
                    Ok(None) => (tf!("{tool} was closed without saving, so nothing changed.", tool = tool.as_str()), false),
                    Err(message) => (message, true),
                });
                Task::none()
            }
            Message::Save => {
                if self.can_edit() {
                    let text = self.editor.text();
                    match self.write(library, &text) {
                        Ok(message) => events.push(Event::Saved(message)),
                        Err(message) => self.note = Some((message, true)),
                    }
                }
                Task::none()
            }
            Message::Close => {
                self.run = next_run();
                self.stop.cancel();
                events.push(Event::Closed);
                Task::none()
            }
            Message::Loaded(..) | Message::Stream(..) | Message::Done(..) | Message::ToolDone(..) => Task::none(),
        };
        (task, events)
    }

    /// Whether the copies are read and nothing is running on the result.
    fn can_edit(&self) -> bool {
        self.busy.is_none() && matches!(self.body, Body::Objects(_) | Body::Whole(_))
    }

    fn pick(&mut self, conflict: usize, source: usize) {
        if !self.can_edit() {
            return;
        }
        let Body::Objects(objects) = &mut self.body else { return };
        let Some(text) = objects.conflicts.get(conflict).and_then(|c| c.sources.get(source)).map(|s| s.text.clone()) else {
            return;
        };
        let item = objects.conflicts[conflict].item;
        objects.plan.items[item].text = text;
        objects.plan.items[item].resolved = true;
        objects.slots[conflict] = Slot {
            mark: Mark::Idle,
            chosen: Some(source),
        };
        self.staged.unstage(item);
        self.editor = code_editor::Content::with_text(&objects.plan.render());
    }

    fn use_as_base(&mut self, copy: Option<usize>) {
        if !self.can_edit() {
            return;
        }
        let Body::Whole(whole) = &self.body else { return };
        let source = match copy {
            Some(n) => whole.file.sources.get(n),
            None => whole.file.vanilla.as_ref(),
        };
        let Some(source) = source else { return };
        self.note = Some((
            if copy.is_some() {
                tf!("Loaded {name}'s version into the editor.", name = source.label.as_str())
            } else {
                t!("Loaded the base game's version into the editor.")
            },
            false,
        ));
        self.editor = code_editor::Content::with_text(&source.text);
    }

    fn start_ai(&mut self, events: &mut Vec<Event>) -> Task<Message> {
        if !self.can_edit() {
            return Task::none();
        }
        let Some(provider) = self.provider.clone() else {
            events.push(Event::SetUpAi);
            return Task::none();
        };
        match &mut self.body {
            Body::Objects(objects) => {
                objects.queue = (0..objects.conflicts.len())
                    .filter(|&n| !objects.plan.items[objects.conflicts[n].item].resolved)
                    .collect();
                objects.failures = 0;
                if objects.queue.is_empty() {
                    return Task::none();
                }
            }
            Body::Whole(_) => {}
            Body::Loading | Body::Failed(_) => return Task::none(),
        }
        self.note = None;
        self.tool_menu = false;
        self.stopping = false;
        self.stop = CancelToken::new();
        self.thinking.clear();
        self.busy = Some(Busy::Ai);
        self.ran = true;
        match &self.body {
            Body::Whole(whole) => {
                let (ctx, file, stop) = (whole.ctx.clone(), whole.file.clone(), self.stop.clone());
                spawn(self.run, move |on| {
                    Finished::Whole(ai::merge_file_checked_cancellable(
                        &provider,
                        &ctx,
                        &file.path,
                        file.vanilla.as_ref(),
                        &file.sources,
                        None,
                        Some(&stop),
                        on,
                    ))
                })
            }
            _ => self.next_object(),
        }
    }

    /// Starts the next queued object, or ends the run when none is left.
    fn next_object(&mut self) -> Task<Message> {
        let Some(provider) = self.provider.clone() else { return Task::none() };
        let Body::Objects(objects) = &mut self.body else { return Task::none() };
        while let Some(n) = objects.queue.pop_front() {
            let conflict = &objects.conflicts[n];
            if objects.plan.items[conflict.item].resolved {
                continue;
            }
            objects.slots[n].mark = Mark::Merging;
            self.thinking.clear();
            let (ctx, vanilla, sources, stop) = (conflict.ctx.clone(), conflict.vanilla.clone(), conflict.sources.clone(), self.stop.clone());
            return spawn(self.run, move |on| {
                Finished::Object(
                    n,
                    ai::merge_checked_cancellable(&provider, &ctx, vanilla.as_ref(), &sources, None, Some(&stop), on),
                )
            });
        }
        self.busy = None;
        self.thinking.clear();
        if objects.failures > 0 {
            self.note = Some((
                tnf!(
                    "{count} object couldn't be merged; hover the row for the reason. They keep the last mod's version.",
                    "{count} objects couldn't be merged; hover the row for the reason. They keep the last mod's version.",
                    count = objects.failures
                ),
                true,
            ));
        }
        Task::none()
    }

    fn finished(&mut self, finished: Finished) -> Task<Message> {
        match finished {
            Finished::Object(n, result) => {
                self.merged_object(n, result);
                self.next_object()
            }
            Finished::Whole(result) => {
                self.merged_whole(result);
                Task::none()
            }
            Finished::Crashed => {
                let message = t!("The merge failed unexpectedly");
                match self.current_object() {
                    Some(n) => {
                        self.merged_object(n, Err(message));
                        self.next_object()
                    }
                    None => {
                        self.merged_whole(Err(message));
                        Task::none()
                    }
                }
            }
        }
    }

    /// The conflict being merged, if the file is merged object by object.
    fn current_object(&self) -> Option<usize> {
        let Body::Objects(objects) = &self.body else { return None };
        objects.slots.iter().position(|slot| slot.mark == Mark::Merging)
    }

    fn merged_object(&mut self, n: usize, result: Result<Checked, String>) {
        let Body::Objects(objects) = &mut self.body else { return };
        let item = objects.conflicts[n].item;
        let outcome = result.and_then(|checked| {
            let text = checked.script.and_then(|script| objects.plan.validate_item(item, &script))?;
            Ok((text, checked.scripts))
        });
        match outcome {
            Ok((text, scripts)) => {
                objects.plan.items[item].text = text;
                objects.plan.items[item].resolved = true;
                objects.slots[n] = Slot {
                    mark: Mark::Merged,
                    chosen: None,
                };
                self.staged.stage(item, scripts);
                self.editor = code_editor::Content::with_text(&objects.plan.render());
            }
            Err(e) => {
                objects.failures += 1;
                objects.slots[n].mark = Mark::Failed(e);
            }
        }
    }

    fn merged_whole(&mut self, result: Result<Checked, String>) {
        self.busy = None;
        self.thinking.clear();
        let Body::Whole(whole) = &mut self.body else { return };
        self.note = Some(match result {
            Ok(checked) => match checked.script {
                Ok(script) => {
                    whole.merged = true;
                    self.editor = code_editor::Content::with_text(&script);
                    (t!("Merged with AI. Review the result below or click Merge Tool… before saving."), false)
                }
                Err(e) => {
                    if !checked.merged.script.trim().is_empty() {
                        self.editor = code_editor::Content::with_text(&checked.merged.script);
                    }
                    (tf!("AI merge was rejected: {error}", error = e.as_str()), true)
                }
            },
            Err(_) if self.stopping => (t!("AI merge was stopped"), false),
            Err(e) => (tf!("AI merge failed: {error}", error = e.as_str()), true),
        });
    }

    /// Merges what's in the editor with one mod's copy in the external tool,
    /// the base game's copy as the base.
    fn start_tool(&mut self, library: &Library, copy: usize) -> Task<Message> {
        if !self.can_edit() {
            return Task::none();
        }
        self.tool_menu = false;
        let command = library.settings.merge_tool.trim().to_owned();
        if command.is_empty() {
            self.note = Some((t!("Choose a merge tool in Preferences, on the Merging page, first."), true));
            return Task::none();
        }
        let Some((_, name, folder)) = self.origins.get(copy) else {
            return Task::none();
        };
        let Ok(theirs) = std::fs::read(folder.join(&self.path)) else {
            self.note = Some((tf!("Could not read {name}'s copy.", name = name.as_str()), true));
            return Task::none();
        };
        let base = library
            .game_dir()
            .and_then(|dir| std::fs::read(dir.join(&self.path)).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        let tool = crate::external_tool::name(&command);
        let request = crate::external_tool::Request {
            command,
            left_label: t!("Merged file"),
            left_text: self.editor.text(),
            right_label: name.clone(),
            right_text: String::from_utf8_lossy(&theirs).into_owned(),
            base,
        };
        self.busy = Some(Busy::Tool);
        self.note = None;
        let run = self.run;
        crate::external_tool::run(request).map(move |result| Message::ToolDone(run, tool.clone(), result))
    }

    /// Refuses to save over a patch that changed since the sheet opened,
    /// which would silently discard that change.
    fn unchanged(&self, library: &Library) -> Result<(), String> {
        let now = patch_context(library);
        if now.is_none() || now != self.context {
            return Err(t!("The collection changed since this merge was opened, so it was not saved"));
        }
        match (&self.baseline, library.patch.as_ref()) {
            (Some(baseline), Some(patch)) if patch.get_file(&self.path) != baseline.as_ref() => {
                Err(t!("The merge in the patch changed since this merge was opened, so it was not saved"))
            }
            _ => Ok(()),
        }
    }

    /// Saves the inline scripts the merge brought, then the file, then which
    /// scripts it ships.
    fn write(&mut self, library: &mut Library, text: &str) -> Result<String, String> {
        let save = self.staged.prepare_save(&file_merge::category(&self.path), text)?;
        self.unchanged(library)?;
        for script in &save.scripts {
            library.save_inline_script(&script.name, &script.script, script.prints.clone())?;
        }
        let message = library.save_file_merge(&self.path, text.as_bytes(), self.prints.clone())?;
        // What this save wrote is not someone else's change, so a retry after
        // a later step fails is allowed.
        self.baseline = library.patch.as_ref().map(|patch| patch.get_file(&self.path).cloned());
        if let Some(names) = save.record_scripts {
            library.set_file_scripts(&self.path, names)?;
        }
        Ok(message)
    }

    /// The label of the AI button and whether it can be pressed; `None` when
    /// there is nothing for the AI to merge.
    fn ai_button(&self) -> Option<(String, bool)> {
        let ready = self.can_edit();
        match &self.body {
            Body::Objects(objects) if !objects.conflicts.is_empty() => {
                let unresolved = objects.unresolved();
                let label = match (self.ran, unresolved) {
                    (true, 1..) => t!("Retry Failed"),
                    (false, 1..) => tnf!("Merge {count} Conflict with AI", "Merge {count} Conflicts with AI", count = unresolved),
                    (_, 0) => t!("Merged"),
                };
                Some((label, ready && unresolved > 0))
            }
            Body::Whole(whole) => {
                let label = match (self.ran, whole.merged) {
                    (false, _) => t!("Merge with AI"),
                    (true, true) => t!("Merged"),
                    (true, false) => t!("Retry Failed"),
                };
                Some((label, ready && !whole.merged))
            }
            _ => None,
        }
    }

    pub fn view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let file_name = self.path.rsplit_once('/').map_or(self.path.as_str(), |(_, file)| file);
        let ready = self.can_edit();
        let mut actions = row![].spacing(8).align_y(iced::Center);
        let tool = button(
            row![icon(icons::TOOLS, 16, p.on_window), text(t!("Merge Tool…")).size(13)]
                .spacing(6)
                .align_y(iced::Center),
        )
        .padding([10, 14])
        .on_press_maybe(ready.then_some(Message::ToggleToolMenu))
        .style(move |_, s| pill(p.container, p.on_window, s));
        actions = actions.push(tooltip(
            tool,
            text(t!("Merge the file below with a mod's copy in your merge tool; what you save there replaces it")).size(12),
            tooltip::Position::Bottom,
        ));
        if let Some((label, enabled)) = self.ai_button() {
            let model = self.provider.as_ref().map(|provider| match &self.body {
                Body::Whole(_) => tf!("Ask {model} to merge this file", model = provider.model_name()),
                _ => tf!("Ask {model} to merge each conflicting object", model = provider.model_name()),
            });
            let ai = button(
                row![icon(icons::AI, 18, p.on_accent), text(label).size(14).color(c(p.on_accent))]
                    .spacing(8)
                    .align_y(iced::Center),
            )
            .padding([10, 18])
            .on_press_maybe(enabled.then_some(Message::MergeAi))
            .style(move |_, s| pill(p.accent, p.on_accent, s));
            actions = actions.push(match model {
                Some(model) => Element::from(tooltip(ai, text(model).size(12), tooltip::Position::Bottom)),
                None => ai.into(),
            });
        }
        actions = actions.push(
            button(text(t!("Save to Patch")).size(14))
                .padding([10, 18])
                .on_press_maybe(ready.then_some(Message::Save))
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
        );
        actions = actions.push(
            button(text(t!("Close")).size(14))
                .padding([10, 18])
                .on_press(Message::Close)
                .style(move |_, s| ghost(p.on_window, s)),
        );
        let head = row![
            column![text(file_name).size(20), text(self.path.as_str()).font(MONO).size(12).color(c(p.muted))]
                .spacing(2)
                .width(Fill),
            actions
        ]
        .spacing(8)
        .align_y(iced::Center);

        let mut body = column![head].spacing(12);
        if self.tool_menu {
            body = body.push(self.tool_menu_view(p));
        }
        if let Some((message, error)) = &self.note {
            body = body.push(banner(p, message.clone(), if *error { p.error } else { p.accent }));
        }
        body = body.push(self.summary_view(p));
        body = body.push(self.result_view(p));
        container(body)
            .padding(12)
            .width(Fill)
            .height(Fill)
            .style(move |_| surface(p.window, p.on_window, 0.0))
            .into()
    }

    fn tool_menu_view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let mut copies = row![text(t!("Merge the file below with")).size(12).color(c(p.muted))]
            .spacing(8)
            .align_y(iced::Center);
        for (n, (_, name, _)) in self.origins.iter().enumerate() {
            copies = copies.push(
                button(text(tf!("{name}'s Copy", name = name.as_str())).size(13))
                    .padding([8, 14])
                    .on_press(Message::MergeTool(n))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
            );
        }
        container(scrollable(copies).direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::default())))
            .padding([10, 14])
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 28.0))
            .into()
    }

    /// The objects (or copies) the merge is made of, one row each.
    fn summary_view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let mut list = column![].spacing(6);
        let (title, description) = match &self.body {
            Body::Loading => (t!("Objects"), t!("Reading each mod's copy…")),
            Body::Failed(_) => (t!("Objects"), t!("This file could not be read.")),
            Body::Objects(objects) => {
                for (index, item) in objects.plan.items.iter().enumerate() {
                    if let Some(row) = self.object_row(p, objects, index, item) {
                        list = list.push(row);
                    }
                }
                (t!("Objects"), describe(&objects.plan))
            }
            Body::Whole(whole) => {
                if let Some(vanilla) = &whole.file.vanilla {
                    list = list.push(copy_row(p, vanilla.label.as_str(), t!("Base game version"), None, None));
                }
                let last = whole.file.sources.len().saturating_sub(1);
                for (n, source) in whole.file.sources.iter().enumerate() {
                    let subtitle = if n == last {
                        t!("Used in game (loaded last)")
                    } else {
                        t!("Overridden by later mods")
                    };
                    let lead = if n == last {
                        icon(icons::OK, 18, p.success)
                    } else {
                        icon(icons::WARNING, 18, p.warning)
                    };
                    list = list.push(copy_row(p, source.label.as_str(), subtitle, Some(n), Some(lead)));
                }
                let winner = whole.file.sources.last().map(|s| s.label.clone()).unwrap_or_default();
                let title = if whole.file.path.to_lowercase().starts_with("common/inline_scripts/") {
                    t!("Inline Script")
                } else {
                    t!("Conflicting File")
                };
                let count = whole.file.sources.len();
                (
                    title,
                    tnf!(
                        "{count} mod ships this file; {winner} wins in game unless merged.",
                        "{count} mods ship this file; {winner} wins in game unless merged.",
                        count = count,
                        winner = winner.as_str()
                    ),
                )
            }
        };
        let card = column![
            text(title).size(14),
            text(description).size(12).color(c(p.muted)),
            scrollable(list).height(Fill)
        ]
        .spacing(6);
        container(card)
            .padding([12, 16])
            .width(Fill)
            .height(Length::FillPortion(2))
            .style(move |_| surface(p.container, p.on_window, 28.0))
            .into()
    }

    fn object_row<'a>(&'a self, p: &'a Palette, objects: &'a Objects, index: usize, item: &'a file_merge::Item) -> Option<Element<'a, Message>> {
        let subtitle = match &item.status {
            Piece::Same => return None,
            Piece::Recovered(from) => tf!("Recovered from {from}", from = from.join(", ")),
            Piece::OneChange(from) => tf!("Only {from} changes this; using its version", from = from.as_str()),
            Piece::Conflict { sources, .. } => tf!(
                "Changed differently by {sources}",
                sources = sources.iter().map(|s| s.label.as_str()).collect::<Vec<_>>().join(", ")
            ),
        };
        let conflict = objects.conflicts.iter().position(|c| c.item == index);
        let lead: Element<'a, Message> = if conflict.is_some() {
            icon(icons::WARNING, 18, p.warning)
        } else {
            space().width(18).into()
        };
        let mut line = row![
            lead,
            column![text(item.key.as_str()).font(MONO).size(13), text(subtitle).size(12).color(c(p.muted))]
                .spacing(2)
                .width(Fill)
        ]
        .spacing(12)
        .align_y(iced::Center);
        if let Some(n) = conflict {
            let slot = &objects.slots[n];
            match &slot.mark {
                Mark::Idle => {}
                Mark::Merging => line = line.push(text(t!("Merging…")).size(12).color(c(p.muted))),
                Mark::Merged => line = line.push(text(t!("Merged")).size(12).color(c(p.success))),
                Mark::Stopped => line = line.push(text(t!("Stopped")).size(12).color(c(p.muted))),
                Mark::Failed(reason) => {
                    line = line.push(tooltip(
                        text(t!("Merge failed")).size(12).color(c(p.error)),
                        text(reason.as_str()).size(12),
                        tooltip::Position::Top,
                    ))
                }
            }
            let editable = self.can_edit();
            let mut chips = row![].spacing(6);
            for (source, version) in objects.conflicts[n].sources.iter().enumerate() {
                let chosen = slot.chosen == Some(source);
                chips = chips.push(tooltip(
                    button(text(version.label.as_str()).size(12))
                        .padding([6, 12])
                        .on_press_maybe(editable.then_some(Message::Pick(n, source)))
                        .style(move |_, s| {
                            if chosen {
                                pill(p.accent, p.on_accent, s)
                            } else {
                                pill(p.container_high, p.on_window, s)
                            }
                        }),
                    text(t!("Whose version to keep")).size(12),
                    tooltip::Position::Top,
                ));
            }
            line = line.push(chips);
        }
        Some(
            container(line)
                .padding([8, 12])
                .width(Fill)
                .style(move |_| surface(p.container_low, p.on_window, 28.0))
                .into(),
        )
    }

    /// The thinking while the AI works, and the text that will be saved.
    fn result_view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let mut section = column![
            text(t!("Merged File")).size(14),
            text(t!(
                "Review and edit before saving. Merging conflicts rebuilds this from the objects above, replacing manual edits."
            ))
            .size(12)
            .color(c(p.muted)),
        ]
        .spacing(4);
        if self.busy == Some(Busy::Ai) {
            let thinking = tail(&self.thinking, 3, 360);
            let label = if self.stopping { t!("Stopping…") } else { t!("Stop") };
            let stop = button(text(label).size(13))
                .padding([8, 16])
                .on_press_maybe((!self.stopping).then_some(Message::Stop))
                .style(move |_, s| pill(p.container_high, p.on_window, s));
            let stop: Element<'a, Message> = if matches!(self.body, Body::Objects(_)) {
                tooltip(stop, text(t!("Stop after the object being merged")).size(12), tooltip::Position::Bottom).into()
            } else {
                stop.into()
            };
            let shown = if thinking.is_empty() { t!("Thinking…") } else { thinking };
            section = section.push(row![text(shown).size(12).color(c(p.muted)).width(Fill), stop].spacing(12).align_y(iced::Center));
        }
        let editor = code_editor(&self.editor)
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
            });
        let editor = if self.can_edit() { editor.on_action(Message::Edit) } else { editor }
            .highlight_with::<ClausewitzHighlighter>(ClausewitzSettings::from_palette(p), clausewitz_highlight::format);
        section = section.push(container(editor).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 20.0)));
        container(section.height(Fill)).width(Fill).height(Length::FillPortion(3)).into()
    }
}

/// One whole copy of the file, to start the merge from.
fn copy_row<'a>(p: &'a Palette, title: &'a str, subtitle: String, copy: Option<usize>, lead: Option<Element<'a, Message>>) -> Element<'a, Message> {
    let lead = lead.unwrap_or_else(|| space().width(18).into());
    let line = row![
        lead,
        column![text(title).size(13), text(subtitle).size(12).color(c(p.muted))].spacing(2).width(Fill),
        button(text(t!("Use as Base")).size(13))
            .padding([6, 14])
            .on_press(Message::UseAsBase(copy))
            .style(move |_, s| ghost(p.accent, s)),
    ]
    .spacing(12)
    .align_y(iced::Center);
    container(line)
        .padding([8, 12])
        .width(Fill)
        .style(move |_| surface(p.container_low, p.on_window, 28.0))
        .into()
}

impl Loaded {
    fn crashed() -> Self {
        Self {
            body: Body::Failed(t!("Reading the mods' copies failed unexpectedly")),
            prints: Vec::new(),
            provider: None,
        }
    }
}

/// Reads every copy of the file and finds the AI provider. Blocking.
fn load(path: &str, origins: &[(String, String, PathBuf)], shared: &Shared, saved: Option<String>, settings: Settings) -> Loaded {
    // The key lives in the system keyring; reading it can block.
    let settings = settings.with_keyring().settings;
    ai::set_instructions(&settings.ai_instructions);
    let provider = settings.ready_provider();
    let (body, prints) = read(path, origins, shared, saved);
    Loaded { body, prints, provider }
}

/// Plans the merge of the file at `path`: object by object when it splits
/// into objects, as one text otherwise. `saved` is what the patch already
/// holds for it, the starting point of a whole-file merge.
fn read(path: &str, origins: &[(String, String, PathBuf)], shared: &Shared, saved: Option<String>) -> (Body, Vec<Print>) {
    let loaded = match merge_dialog::load_file(path, origins, shared.game_dir.as_deref()) {
        Ok(loaded) => loaded,
        Err(problem) => return (Body::Failed(problem), Vec::new()),
    };
    let category = file_merge::category(path);
    match loaded {
        FileLoad::Objects(plan, prints) => {
            let conflicts: Vec<Conflict> = plan
                .conflicts()
                .filter_map(|(item, found)| {
                    let Piece::Conflict { sources, vanilla } = &found.status else { return None };
                    let versions: Vec<(String, String)> = sources.iter().map(|s| (s.label.clone(), s.text.clone())).collect();
                    let ctx = MergeContext {
                        category: category.clone(),
                        key: found.key.clone(),
                        game_version: shared.game_version.clone(),
                        is_fios: conflicts::is_fios(&category),
                        replace_path_mods: shared.replace_path_mods.clone(),
                        prints: prints.clone(),
                        inline: inline_scripts::replacement_groups(
                            vanilla.as_ref().map(|v| v.text.as_str()),
                            &versions,
                            &shared.roots,
                            shared.game_dir.as_deref(),
                        ),
                        ..Default::default()
                    };
                    let vanilla = if shared.replace_path_mods.is_empty() { vanilla.clone() } else { None };
                    Some(Conflict {
                        item,
                        ctx,
                        vanilla,
                        sources: sources.clone(),
                    })
                })
                .collect();
            let slots = conflicts
                .iter()
                .map(|c| Slot {
                    mark: Mark::Idle,
                    chosen: c.sources.len().checked_sub(1),
                })
                .collect();
            (
                Body::Objects(Box::new(Objects {
                    plan,
                    conflicts,
                    slots,
                    queue: VecDeque::new(),
                    failures: 0,
                })),
                prints,
            )
        }
        FileLoad::Whole(file, prints) => {
            let ctx = MergeContext {
                category: category.clone(),
                key: path.to_owned(),
                game_version: shared.game_version.clone(),
                is_fios: conflicts::is_fios(&category),
                prints: prints.clone(),
                ..Default::default()
            };
            let initial = saved.or_else(|| file.sources.last().map(|s| s.text.clone())).unwrap_or_default();
            (
                Body::Whole(Box::new(Whole {
                    file,
                    ctx,
                    initial,
                    merged: false,
                })),
                prints,
            )
        }
    }
}

/// Runs `work` off the UI thread, streaming the model's reasoning while it
/// runs.
fn spawn(run: u64, work: impl FnOnce(&mut dyn FnMut(Progress)) -> Finished + Send + 'static) -> Task<Message> {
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
                    let _ = out.send(Message::Stream(run, progress)).await;
                }
                if job.is_finished() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            while let Ok(progress) = rx.try_recv() {
                let _ = out.send(Message::Stream(run, progress)).await;
            }
            let finished = job.await.unwrap_or(Finished::Crashed);
            let _ = out.send(Message::Done(run, Box::new(finished))).await;
        },
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use super::*;

    const BUILDINGS: &str = "common/buildings/00_test.txt";
    const LAB_AND_FARM_A: &str = "lab = { cost = 1 }\nfarm = { cost = 5 }\nonly_a = { cost = 9 }\n";
    const LAB_AND_FARM_B: &str = "lab = { cost = 2 }\nfarm = { cost = 6 }\n";

    fn provider() -> Provider {
        Provider::Anthropic {
            api_key: "key".into(),
            model: "model".into(),
        }
    }

    /// A library whose merged patch is open and already in the load order,
    /// so saving touches only the given folder.
    fn library_with_patch(name: &str) -> (PathBuf, Library) {
        let root = std::env::temp_dir().join(format!("drukhal-file-merge-{name}-{}", std::process::id()));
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
        (root, library)
    }

    fn write_copies(root: &Path, path: &str, a: &str, b: &str) -> Vec<(String, String, PathBuf)> {
        [("Mod A", a), ("Mod B", b)]
            .into_iter()
            .map(|(label, text)| {
                let folder = root.join(label);
                std::fs::create_dir_all(folder.join(path).parent().unwrap()).unwrap();
                std::fs::write(folder.join(path), text).unwrap();
                (format!("id_{label}"), label.to_owned(), folder)
            })
            .collect()
    }

    /// The sheet for `path`, as opened on `library`, with both copies read.
    fn opened(library: &mut Library, root: &Path, path: &str, a: &str, b: &str, provider: Option<Provider>) -> State {
        let origins = write_copies(root, path, a, b);
        let baseline = library.patch.as_ref().map(|patch| patch.get_file(path).cloned());
        let mut state = State::new(path.to_owned(), origins.clone(), baseline, patch_context(library));
        let shared = Shared {
            roots: Vec::new(),
            game_dir: None,
            game_version: None,
            replace_path_mods: Vec::new(),
        };
        let (body, prints) = read(path, &origins, &shared, None);
        let run = state.run;
        let _ = state.update(library, Message::Loaded(run, Box::new(Loaded { body, prints, provider })));
        state
    }

    fn checked(script: &str) -> Checked {
        Checked {
            merged: ai::Merged {
                script: script.into(),
                notes: String::new(),
                usage: None,
            },
            script: Ok(script.into()),
            problems: Vec::new(),
            retried: false,
            scripts: Vec::new(),
        }
    }

    fn rejected(script: &str, why: &str) -> Checked {
        Checked {
            script: Err(why.into()),
            ..checked(script)
        }
    }

    fn saved_text(library: &Library, path: &str) -> String {
        library.patch.as_ref().unwrap().read_file(path).unwrap()
    }

    #[test]
    fn objects_only_one_mod_changed_are_kept_and_only_the_disagreement_is_left_to_merge() {
        let (root, mut library) = library_with_patch("plan");

        let state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, None);

        let Body::Objects(objects) = &state.body else {
            panic!("buildings split into objects")
        };
        assert_eq!(objects.conflicts.iter().map(|c| c.ctx.key.as_str()).collect::<Vec<_>>(), ["lab", "farm"]);
        assert_eq!(
            objects.plan.items.iter().find(|i| i.key == "only_a").unwrap().status,
            Piece::Recovered(vec!["Mod A".into()])
        );
        assert_eq!(state.ai_button(), Some(("Merge 2 Conflicts with AI".into(), true)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn choosing_a_mods_version_settles_the_conflict_and_is_what_gets_saved() {
        let (root, mut library) = library_with_patch("pick");
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, None);

        let _ = state.update(&mut library, Message::Pick(0, 0));
        let (_, events) = state.update(&mut library, Message::Save);

        assert!(matches!(events.as_slice(), [Event::Saved(_)]), "{events:?} {:?}", state.note);
        let saved = saved_text(&library, BUILDINGS);
        assert!(saved.contains("lab = { cost = 1 }"), "{saved}");
        assert!(
            saved.contains("farm = { cost = 6 }"),
            "the unpicked conflict keeps the winner's version: {saved}"
        );
        assert!(library.merged_file(BUILDINGS));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_ai_merge_replaces_the_object_in_the_editor_and_leaves_the_others_alone() {
        let (root, mut library) = library_with_patch("ai");
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, Some(provider()));
        let _ = state.update(&mut library, Message::MergeAi);
        let run = state.run;

        let _ = state.update(
            &mut library,
            Message::Done(run, Box::new(Finished::Object(0, Ok(checked("lab = { cost = 3 }"))))),
        );

        let text = state.editor.text();
        assert!(text.contains("lab = { cost = 3 }") && text.contains("farm = { cost = 6 }"), "{text}");
        let Body::Objects(objects) = &state.body else { panic!("objects") };
        assert_eq!(objects.slots[0].mark, Mark::Merged);
        assert_eq!(objects.slots[1].mark, Mark::Merging, "the next conflict starts right after");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_rejected_merge_keeps_the_last_mods_version_and_offers_a_retry() {
        let (root, mut library) = library_with_patch("rejected");
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, Some(provider()));
        let _ = state.update(&mut library, Message::MergeAi);
        let run = state.run;
        let _ = state.update(
            &mut library,
            Message::Done(run, Box::new(Finished::Object(0, Ok(rejected("lab = { ", "unbalanced braces"))))),
        );

        let _ = state.update(
            &mut library,
            Message::Done(run, Box::new(Finished::Object(1, Ok(checked("farm = { cost = 7 }"))))),
        );

        let Body::Objects(objects) = &state.body else { panic!("objects") };
        assert_eq!(objects.slots[0].mark, Mark::Failed("unbalanced braces".into()));
        assert!(state.editor.text().contains("lab = { cost = 2 }"), "{}", state.editor.text());
        assert_eq!(state.ai_button(), Some(("Retry Failed".into(), true)));
        assert!(
            state
                .note
                .as_ref()
                .is_some_and(|(message, error)| *error && message.starts_with("1 object couldn't be merged")),
            "{:?}",
            state.note
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_ai_answer_for_another_object_than_the_one_asked_is_rejected() {
        let (root, mut library) = library_with_patch("wrong-object");
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, Some(provider()));
        let _ = state.update(&mut library, Message::MergeAi);
        let run = state.run;

        let _ = state.update(
            &mut library,
            Message::Done(run, Box::new(Finished::Object(0, Ok(checked("farm = { cost = 7 }"))))),
        );

        let Body::Objects(objects) = &state.body else { panic!("objects") };
        assert!(matches!(objects.slots[0].mark, Mark::Failed(_)), "{:?}", objects.slots[0].mark);
        assert!(!objects.plan.items[0].resolved);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stop_lets_the_object_in_progress_end_and_starts_no_more() {
        let (root, mut library) = library_with_patch("stop");
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, Some(provider()));
        let _ = state.update(&mut library, Message::MergeAi);
        let _ = state.update(&mut library, Message::Stop);
        let run = state.run;

        let _ = state.update(
            &mut library,
            Message::Done(run, Box::new(Finished::Object(0, Ok(checked("lab = { cost = 3 }"))))),
        );

        let Body::Objects(objects) = &state.body else { panic!("objects") };
        assert_eq!(objects.slots[0].mark, Mark::Merged, "the object in progress is kept");
        assert_eq!(objects.slots[1].mark, Mark::Stopped, "the second object never started");
        assert!(state.busy.is_none());
        assert_eq!(state.note, None, "stopping is not a failure");
        assert!(!state.stop.is_cancelled(), "the merge in progress was not cancelled");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saving_again_after_a_save_that_was_not_finished_is_not_refused() {
        let (root, mut library) = library_with_patch("retry");
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, None);
        let _ = state.update(&mut library, Message::Save);

        let (_, events) = state.update(&mut library, Message::Save);

        assert!(matches!(events.as_slice(), [Event::Saved(_)]), "{:?}", state.note);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_text_files_that_can_be_merged_open() {
        let (root, library) = library_with_patch("open");
        let origins = write_copies(&root, "gfx/models/ship.mesh", "a", "b");
        let mut analysis = Analysis {
            revision: 0,
            names: vec!["Mod A".into(), "Mod B".into()],
            ids: vec!["id_a".into(), "id_b".into()],
            roots: origins.iter().map(|o| Some(o.2.clone())).collect(),
            report: Default::default(),
            simple: HashMap::new(),
            depends_on: Vec::new(),
            vanilla_fios: Vec::new(),
            seconds: 0.0,
        };
        analysis.report.files = ["gfx/models/ship.mesh", BUILDINGS]
            .map(|path| drukhal_core::merge::conflicts::FileConflict {
                path: path.into(),
                mods: vec![0, 1],
            })
            .into();
        let analysis = Arc::new(analysis);

        assert!(State::open(&analysis, &library, 0).is_none());
        assert!(State::open(&analysis, &library, 1).is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_answer_from_a_closed_sheet_is_ignored() {
        let (root, mut library) = library_with_patch("closed");
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, Some(provider()));
        let _ = state.update(&mut library, Message::MergeAi);
        let run = state.run;
        let (_, events) = state.update(&mut library, Message::Close);
        assert_eq!(events, [Event::Closed]);

        let _ = state.update(
            &mut library,
            Message::Done(run, Box::new(Finished::Object(0, Ok(checked("lab = { cost = 3 }"))))),
        );

        assert!(!state.editor.text().contains("cost = 3"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn without_a_provider_the_ai_button_asks_the_host_for_the_settings() {
        let (root, mut library) = library_with_patch("no-ai");
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, None);

        let (_, events) = state.update(&mut library, Message::MergeAi);

        assert_eq!(events, [Event::SetUpAi]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_merge_is_not_saved_over_one_that_changed_since_the_sheet_opened() {
        let (root, mut library) = library_with_patch("changed");
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, None);
        let user_dir = library.user_dir.clone();
        library
            .patch
            .as_mut()
            .unwrap()
            .save_file(&user_dir, None, BUILDINGS, "lab = { cost = 9 }\n", Vec::new())
            .unwrap();

        let (_, events) = state.update(&mut library, Message::Save);

        assert!(events.is_empty());
        assert!(state.note.as_ref().is_some_and(|(_, error)| *error), "{:?}", state.note);
        assert_eq!(saved_text(&library, BUILDINGS), "lab = { cost = 9 }\n");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nothing_is_saved_once_the_collection_has_changed() {
        let (root, mut library) = library_with_patch("collection");
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, None);
        library.collections.active = "Another".into();

        let (_, events) = state.update(&mut library, Message::Save);

        assert!(events.is_empty());
        assert!(!library.merged_file(BUILDINGS));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nothing_is_saved_when_the_patch_was_not_open_to_check() {
        let (root, mut library) = library_with_patch("closed-patch");
        library.patch = None;
        let mut state = opened(&mut library, &root, BUILDINGS, LAB_AND_FARM_A, LAB_AND_FARM_B, None);
        library.open_patch();

        let (_, events) = state.update(&mut library, Message::Save);

        assert!(events.is_empty());
        assert!(!library.merged_file(BUILDINGS));
        std::fs::remove_dir_all(root).unwrap();
    }

    const INLINE: &str = "common/inline_scripts/districts/test.txt";

    #[test]
    fn an_inline_script_starts_from_the_last_copy_and_a_copy_can_be_loaded_as_the_base() {
        let (root, mut library) = library_with_patch("whole");
        let mut state = opened(
            &mut library,
            &root,
            INLINE,
            "triggered_name = { text = a }\n",
            "triggered_name = { text = b }\n",
            None,
        );
        assert_eq!(state.editor.text(), "triggered_name = { text = b }\n");

        let _ = state.update(&mut library, Message::UseAsBase(Some(0)));
        let (_, events) = state.update(&mut library, Message::Save);

        assert!(matches!(events.as_slice(), [Event::Saved(_)]), "{:?}", state.note);
        assert_eq!(saved_text(&library, INLINE), "triggered_name = { text = a }\n");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_rejected_whole_file_merge_shows_the_answer_for_fixing_and_offers_a_retry() {
        let (root, mut library) = library_with_patch("whole-rejected");
        let mut state = opened(
            &mut library,
            &root,
            INLINE,
            "triggered_name = { text = a }\n",
            "triggered_name = { text = b }\n",
            Some(provider()),
        );
        let _ = state.update(&mut library, Message::MergeAi);
        let run = state.run;

        let _ = state.update(
            &mut library,
            Message::Done(run, Box::new(Finished::Whole(Ok(rejected("triggered_name = { text = ", "syntax error"))))),
        );

        assert_eq!(state.editor.text(), "triggered_name = { text = ");
        assert_eq!(state.note, Some(("AI merge was rejected: syntax error".into(), true)));
        assert_eq!(state.ai_button(), Some(("Retry Failed".into(), true)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_whole_file_merge_that_passes_is_in_the_editor_and_cannot_be_asked_again() {
        let (root, mut library) = library_with_patch("whole-merged");
        let mut state = opened(
            &mut library,
            &root,
            INLINE,
            "triggered_name = { text = a }\n",
            "triggered_name = { text = b }\n",
            Some(provider()),
        );
        let _ = state.update(&mut library, Message::MergeAi);
        let run = state.run;

        let _ = state.update(
            &mut library,
            Message::Done(run, Box::new(Finished::Whole(Ok(checked("triggered_name = { text = ab }\n"))))),
        );

        assert_eq!(state.editor.text(), "triggered_name = { text = ab }\n");
        assert_eq!(state.ai_button(), Some(("Merged".into(), false)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_merged_before_says_so_and_starts_the_whole_file_from_what_is_saved() {
        let (root, mut library) = library_with_patch("merged-before");
        let user_dir = library.user_dir.clone();
        library
            .patch
            .as_mut()
            .unwrap()
            .save_file(&user_dir, None, INLINE, "triggered_name = { text = saved }\n", Vec::new())
            .unwrap();
        let origins = write_copies(&root, INLINE, "triggered_name = { text = a }\n", "triggered_name = { text = b }\n");
        let saved = library.patch.as_ref().unwrap().read_file(INLINE).ok();
        let baseline = library.patch.as_ref().map(|patch| patch.get_file(INLINE).cloned());

        let state = State::new(INLINE.into(), origins.clone(), baseline, patch_context(&library));
        let shared = Shared {
            roots: Vec::new(),
            game_dir: None,
            game_version: None,
            replace_path_mods: Vec::new(),
        };
        let (body, _) = read(INLINE, &origins, &shared, saved);

        assert!(
            state
                .note
                .as_ref()
                .is_some_and(|(message, error)| message.starts_with("This file was merged before") && !*error)
        );
        let Body::Whole(whole) = body else { panic!("whole") };
        assert_eq!(whole.initial, "triggered_name = { text = saved }\n");
        std::fs::remove_dir_all(root).unwrap();
    }
}
