//! The Logs page: what the last session's `error.log` says, credited to the
//! mods whose files it mentions. Problems come first, with a way to ask the
//! AI what one means, to report it, or to have the mod's object fixed in the
//! merged patch; errors known to be harmless follow, explained. Also where a
//! crash hunt can start.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use drukhal_core::merge::ai::{self, CancelToken, Provider};
use drukhal_core::merge::file_merge;
use drukhal_core::merge::patch::{self, Print};
use drukhal_core::merge::source::{self, Files, Source};
use drukhal_core::merge_dialog;
use drukhal_core::mods::archive;
use drukhal_core::paradox::error_log::{self, Entry, Group, Kind, Report};
use drukhal_core::paradox::suggest::{self, HarmlessSuggestion, NoteSuggestion};
use iced::futures::SinkExt;
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, text_editor};
use iced::{Background, Border, Color, Element, Fill, Shadow, Task, Vector};

use crate::clausewitz_highlight::{self, ClausewitzHighlighter, ClausewitzSettings};
use crate::code_editor::{self, code_editor};
use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, alpha, c, ghost, icon, icons, pill, surface};
use crate::tool_ui::{self, AiThinking};

/// What the AI said about one error, or why it couldn't.
struct Answer {
    text: String,
    error: bool,
}

/// The object a problem points into, on its way to a fix.
#[derive(Debug, Clone)]
struct Target {
    category: String,
    key: String,
    mod_id: String,
    mod_name: String,
    mod_file: String,
    mod_text: String,
    /// The game's own version of the object, when it defines one.
    game: Option<Source>,
}

/// A checked fix, as it comes back from the AI.
#[derive(Debug, Clone)]
pub struct Draft {
    target: Target,
    script: String,
    notes: String,
    /// Why the validator rejected the answer; it's kept as a draft then.
    rejected: Option<String>,
}

/// The fix being reviewed before it goes into the merged patch.
struct Fix {
    target: Target,
    editor: code_editor::Content,
    notes: String,
    rejected: Option<String>,
    /// Still waiting for the AI.
    working: bool,
    stopping: bool,
    /// Why saving failed, if it did.
    error: Option<String>,
    /// The player explicitly accepted a result that failed validation.
    accepted: bool,
    /// Started from the mod's own copy, without the AI.
    by_hand: bool,
    /// Which request opened this fix; an AI answer for another one is stale.
    run: u64,
    thinking: AiThinking,
}

/// Whether an AI answer for request `run` belongs to the fix that is open.
fn is_current(fix: Option<&Fix>, run: u64) -> bool {
    fix.is_some_and(|fix| fix.run == run)
}

/// The merge (category, key) each shown problem entry (group, entry) points
/// at, once looked up.
type Fixable = HashMap<(usize, usize), Option<(String, String)>>;

/// The text of a suggestion, shown before it goes to GitHub.
struct Suggestion {
    title: String,
    body: String,
}

pub struct State {
    report: Report,
    log: PathBuf,
    /// When the log was written, in Unix seconds.
    modified: Option<u64>,
    /// Harmless kinds whose entries are unfolded.
    open: HashSet<Kind>,
    /// Problem groups whose entries are unfolded.
    open_groups: HashSet<usize>,
    /// AI answers by error message.
    answers: HashMap<String, Answer>,
    /// The error an answer is being fetched for.
    explaining: Option<String>,
    /// The merge (category, key) each problem entry (group, entry) points
    /// at, found when the entry is first shown. Parsing the mod files is too
    /// slow to do for every entry on each refresh.
    fixable: RefCell<Fixable>,
    files: Files,
    fix: Option<Fix>,
    fix_runs: u64,
    /// The in-flight Fix This Error request, stopped by the Stop button.
    fix_cancel: Option<CancelToken>,
    suggestion: Option<Suggestion>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Refresh,
    ToggleKind(Kind),
    ToggleGroup(usize),
    Explain(usize, usize),
    Explained(String, Result<String, String>),
    FixStart(usize, usize),
    FixByHand(usize, usize),
    FixStream(u64, ai::Progress),
    FixReady(u64, Box<Result<Draft, String>>),
    FixStop,
    ToggleFixThinking,
    FixThinkingScrolled(bool),
    FixUseAnyway,
    FixEdit(text_editor::Action),
    FixSave,
    FixClose,
    OpenFile(usize, usize),
    OpenLog,
    SuggestNote(usize, usize),
    SuggestHarmless(usize, usize),
    SuggestClose,
    SuggestOpen,
    FindCrash,
}

impl State {
    pub fn new(library: &Library) -> Self {
        let mut state = Self {
            report: Report::default(),
            log: error_log::path(&library.user_dir),
            modified: None,
            open: HashSet::new(),
            open_groups: HashSet::new(),
            answers: HashMap::new(),
            explaining: None,
            fixable: RefCell::default(),
            files: Files::default(),
            fix: None,
            fix_runs: 0,
            fix_cancel: None,
            suggestion: None,
        };
        state.refresh(library);
        state
    }

    /// Reads the log and its report again.
    pub fn refresh(&mut self, library: &Library) {
        self.report = library.error_report();
        self.modified = std::fs::metadata(&self.log)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        self.fixable.borrow_mut().clear();
        self.files = Files::default();
        // The first problem group is unfolded already.
        if let Some(g) = self.first_problem_group()
            && self.open_groups.is_empty()
        {
            self.open_groups.insert(g);
        }
    }

    fn first_problem_group(&self) -> Option<usize> {
        self.report.groups.iter().position(|g| g.entries.iter().any(|e| e.kind == Kind::Problem))
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Option<(String, bool)>) {
        let mut notice = None;
        let task = match message {
            Message::Refresh => {
                self.refresh(library);
                Task::none()
            }
            Message::ToggleKind(kind) => {
                if !self.open.remove(&kind) {
                    self.open.insert(kind);
                }
                Task::none()
            }
            Message::ToggleGroup(group) => {
                if !self.open_groups.remove(&group) {
                    self.open_groups.insert(group);
                }
                Task::none()
            }
            Message::Explain(group, entry) => {
                if library.settings.ready_provider().is_none() && !library.settings.key_in_keyring {
                    notice = Some((t!("Add an AI provider in Settings to have errors explained"), true));
                    Task::none()
                } else {
                    self.explain(library, group, entry)
                }
            }
            Message::Explained(key, result) => {
                self.explaining = None;
                self.answers.insert(
                    key,
                    match result {
                        Ok(text) => Answer { text, error: false },
                        Err(e) => Answer { text: e, error: true },
                    },
                );
                Task::none()
            }
            Message::FixStart(group, entry) => {
                if library.settings.ready_provider().is_none() && !library.settings.key_in_keyring {
                    notice = Some((t!("Add an AI provider in Settings to have errors fixed"), true));
                    return (Task::none(), notice);
                }
                let Some(target) = self.target(library, group, entry) else {
                    notice = Some((t!("This error doesn't point at an object that can be fixed"), true));
                    return (Task::none(), notice);
                };
                let Some(message) = self.report.groups.get(group).and_then(|g| g.entries.get(entry)).map(|e| e.message.clone()) else {
                    notice = Some((t!("This error is gone; refresh the log"), true));
                    return (Task::none(), notice);
                };
                let cancel = CancelToken::new();
                let job_cancel = cancel.clone();
                let settings = library.settings.clone();
                self.fix_runs += 1;
                let run = self.fix_runs;
                let mut thinking = AiThinking::default();
                let _ = thinking.start();
                self.fix = Some(Fix {
                    target: target.clone(),
                    editor: code_editor::Content::with_text(""),
                    notes: String::new(),
                    rejected: None,
                    working: true,
                    stopping: false,
                    error: None,
                    accepted: false,
                    by_hand: false,
                    run,
                    thinking,
                });
                self.fix_cancel = Some(cancel);
                let (tx, rx) = std::sync::mpsc::channel::<ai::Progress>();
                Task::stream(iced::stream::channel(
                    32,
                    move |mut out: iced::futures::channel::mpsc::Sender<Message>| async move {
                        let job = tokio::task::spawn_blocking(move || {
                            let settings = settings.with_keyring().settings;
                            let provider = settings
                                .ready_provider()
                                .ok_or_else(|| t!("Add an AI provider in Settings to have errors fixed"))?;
                            ai::set_instructions(&settings.ai_instructions);
                            fix_with_ai(&provider, &target, &message, &job_cancel, &mut |p| {
                                let _ = tx.send(p);
                            })
                        });
                        loop {
                            match rx.try_recv() {
                                Ok(progress) => {
                                    let _ = out.send(Message::FixStream(run, progress)).await;
                                    continue;
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
                            }
                            if job.is_finished() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                        while let Ok(progress) = rx.try_recv() {
                            let _ = out.send(Message::FixStream(run, progress)).await;
                        }
                        let result = match job.await {
                            Ok(result) => result,
                            Err(_) => Err(t!("The request failed unexpectedly").to_owned()),
                        };
                        let _ = out.send(Message::FixReady(run, Box::new(result))).await;
                    },
                ))
            }
            Message::FixByHand(group, entry) => {
                let Some(target) = self.target(library, group, entry) else {
                    notice = Some((t!("This error doesn't point at an object that can be fixed"), true));
                    return (Task::none(), notice);
                };
                self.fix_runs += 1;
                self.fix = Some(Fix {
                    run: self.fix_runs,
                    editor: code_editor::Content::with_text(&target.mod_text),
                    target,
                    notes: t!("Change the copy below, then save it to the merged patch. Rescan to see what's left."),
                    rejected: None,
                    working: false,
                    stopping: false,
                    error: None,
                    accepted: false,
                    by_hand: true,
                    thinking: AiThinking::default(),
                });
                Task::none()
            }
            Message::FixStream(run, progress) => {
                if let Some(fix) = &mut self.fix
                    && fix.run == run
                {
                    fix.thinking.push(progress);
                    if fix.thinking.expanded && !fix.thinking.detached {
                        return (tool_ui::snap_to_end(fix_thinking_id()), notice);
                    }
                }
                Task::none()
            }
            Message::FixReady(run, result) => {
                if !is_current(self.fix.as_ref(), run) {
                    return (Task::none(), notice);
                }
                let cancelled = self.fix_cancel.as_ref().is_some_and(CancelToken::is_cancelled);
                self.fix_cancel = None;
                if cancelled {
                    if let Some(fix) = &mut self.fix {
                        fix.working = false;
                        fix.stopping = false;
                        fix.error = Some(t!("Fix stopped"));
                    }
                    return (Task::none(), notice);
                }
                match *result {
                    Ok(draft) => {
                        let thinking = self.fix.take().map(|f| f.thinking).unwrap_or_default();
                        let mut fix = Fix {
                            target: draft.target,
                            editor: code_editor::Content::with_text(&draft.script),
                            notes: draft.notes,
                            rejected: draft.rejected,
                            working: false,
                            stopping: false,
                            error: None,
                            accepted: false,
                            by_hand: false,
                            run,
                            thinking,
                        };
                        if fix.rejected.is_some() {
                            // A rejected answer is a draft to correct, not the fix.
                            fix.error = None;
                        }
                        self.fix = Some(fix);
                    }
                    Err(e) => {
                        if let Some(fix) = &mut self.fix {
                            fix.working = false;
                            fix.stopping = false;
                            fix.error = Some(e);
                        }
                    }
                }
                Task::none()
            }
            Message::FixStop => {
                if let Some(cancel) = &self.fix_cancel {
                    cancel.cancel();
                    if let Some(fix) = &mut self.fix {
                        fix.stopping = true;
                    }
                    notice = Some((t!("Stopping the fix…"), false));
                }
                Task::none()
            }
            Message::ToggleFixThinking => {
                if let Some(fix) = &mut self.fix {
                    fix.thinking.expanded = !fix.thinking.expanded;
                    if fix.thinking.expanded {
                        fix.thinking.detached = false;
                        return (tool_ui::snap_to_end(fix_thinking_id()), notice);
                    }
                }
                Task::none()
            }
            Message::FixThinkingScrolled(at_end) => {
                if let Some(fix) = &mut self.fix {
                    fix.thinking.detached = !at_end;
                }
                Task::none()
            }
            Message::FixUseAnyway => {
                if let Some(fix) = &mut self.fix
                    && fix.rejected.is_some()
                {
                    fix.accepted = true;
                }
                Task::none()
            }
            Message::FixEdit(action) => {
                if let Some(fix) = &mut self.fix {
                    fix.editor.perform(action);
                }
                Task::none()
            }
            Message::FixSave => {
                if let Some(fix) = &mut self.fix {
                    if fix.rejected.is_some() && !fix.accepted {
                        fix.error = Some(t!("This result failed validation. Use It Anyway to save it, or fix it by hand."));
                        return (Task::none(), notice);
                    }
                    match prepare_save(&fix.target, &fix.editor.text()) {
                        Ok((script, prints)) => match library.save_merge(&fix.target.category, &fix.target.key, &script, prints) {
                            Ok(saved) => {
                                notice = Some((saved, false));
                                self.fix = None;
                                self.refresh(library);
                            }
                            Err(e) => fix.error = Some(e),
                        },
                        Err(e) => fix.error = Some(e),
                    }
                }
                Task::none()
            }
            Message::FixClose => {
                self.close_fix();
                Task::none()
            }
            Message::OpenFile(group, entry) => {
                notice = Some(match self.report.groups.get(group).and_then(|g| g.entries.get(entry).map(|e| (g, e))) {
                    Some((group, entry)) => open_group_file(library, group, entry),
                    None => (t!("This error is gone; refresh the log"), true),
                });
                Task::none()
            }
            Message::OpenLog => {
                notice = Some(match drukhal_core::platform::open(&self.log.to_string_lossy()) {
                    Ok(()) => (String::new(), false),
                    Err(e) => (tf!("Could not open the log: {error}", error = e), true),
                });
                Task::none()
            }
            Message::SuggestNote(group, entry) => {
                self.suggestion = self
                    .report
                    .groups
                    .get(group)
                    .and_then(|g| g.entries.get(entry).map(|e| (g, e)))
                    .and_then(|(g, e)| note_suggestion(library, g, e));
                Task::none()
            }
            Message::SuggestHarmless(group, entry) => {
                self.suggestion = self
                    .report
                    .groups
                    .get(group)
                    .and_then(|g| g.entries.get(entry).map(|e| (g, e)))
                    .map(|(g, e)| harmless_suggestion(library, g, e));
                Task::none()
            }
            Message::SuggestClose => {
                self.suggestion = None;
                Task::none()
            }
            Message::SuggestOpen => {
                if let Some(s) = self.suggestion.take() {
                    let url = suggest::issue_url(&s.title, &s.body);
                    notice = Some(match drukhal_core::platform::open(&url) {
                        Ok(()) => (String::new(), false),
                        Err(e) => (tf!("Could not open GitHub: {error}", error = e), true),
                    });
                }
                Task::none()
            }
            Message::FindCrash => Task::none(),
        };
        (task, notice.filter(|(message, _)| !message.is_empty()))
    }

    /// Closes a sheet if Escape should. Returns whether it did.
    pub fn escape(&mut self) -> bool {
        if self.fix.is_some() {
            self.close_fix();
            return true;
        }
        self.suggestion.take().is_some()
    }

    /// Drops the open fix and stops the AI request still working on it.
    fn close_fix(&mut self) {
        if let Some(cancel) = self.fix_cancel.take() {
            cancel.cancel();
        }
        self.fix = None;
    }

    /// The merge (category, key) a problem entry points at, if it points at
    /// an object.
    fn merge_of(&self, library: &Library, group: usize, entry: usize) -> Option<(String, String)> {
        self.fixable
            .borrow_mut()
            .entry((group, entry))
            .or_insert_with(|| self.locate(library, &self.files, group, entry).map(|t| (t.category, t.key)))
            .clone()
    }

    /// The object a problem points into, with the game's version of it.
    fn target(&self, library: &Library, group: usize, entry: usize) -> Option<Target> {
        let mut target = self.locate(library, &self.files, group, entry)?;
        target.game = library.game_dir().and_then(|dir| {
            source::vanilla_many(&dir, &target.category, std::slice::from_ref(&target.key))
                .get(&target.key)
                .cloned()
        });
        Some(target)
    }

    /// The object a problem points into, if it points into one, without the
    /// game's version of it.
    fn locate(&self, library: &Library, files: &Files, group: usize, entry: usize) -> Option<Target> {
        let group = self.report.groups.get(group)?;
        let entry = group.entries.get(entry)?;
        // The patch's own errors are best fixed by changing the merge.
        if group.is_patch {
            return None;
        }
        let id = group.mod_id.clone()?;
        let file = entry.file.clone()?;
        if !error_log::is_inside(&file) || !file.to_ascii_lowercase().ends_with(".txt") {
            return None;
        }
        let category = file_merge::category(&file);
        if category == "localisation" {
            return None;
        }
        let modulus = library.state.mods.iter().find(|m| m.id == id)?;
        let root = archive::cached(modulus.content.as_deref()?)?;
        let line = error_log::find_line(&entry.message, &file)?;
        let (key, mod_text) = files.object_at(&root, &file, &category, line)?;
        Some(Target {
            category,
            key,
            mod_id: id,
            mod_name: group.label.clone(),
            mod_file: file,
            mod_text,
            game: None,
        })
    }

    /// Asks the AI what an error means, sending the file around it.
    fn explain(&mut self, library: &Library, group: usize, entry: usize) -> Task<Message> {
        if library.settings.ready_provider().is_none() && !library.settings.key_in_keyring {
            return Task::none();
        }
        let Some(entry) = self.report.groups.get(group).and_then(|g| g.entries.get(entry)) else {
            return Task::none();
        };
        let message = entry.message.clone();
        if self.answers.contains_key(&message) || self.explaining.as_deref() == Some(message.as_str()) {
            return Task::none();
        }
        let excerpt = self.report.groups[group]
            .mod_id
            .as_deref()
            .and_then(|id| {
                let m = library.state.mods.iter().find(|m| m.id == id)?;
                let root = archive::cached(m.content.as_deref()?)?;
                Some((root, entry.file.clone()?))
            })
            .and_then(|(root, file)| {
                let path = drukhal_core::merge::source::contained(&root, &file)?;
                let text = String::from_utf8_lossy(&std::fs::read(path).ok()?).into_owned();
                let line = error_log::find_line(&message, &file);
                Some((file, error_log::excerpt(&text, line, 15, 6000)))
            });
        let mod_name = self.report.groups[group].mod_id.as_ref().map(|_| self.report.groups[group].label.clone());
        let game_version = library.game_version().map(str::to_owned);
        let settings = library.settings.clone();
        self.explaining = Some(message.clone());
        let key = message.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let settings = settings.with_keyring().settings;
                    let provider = settings
                        .ready_provider()
                        .ok_or_else(|| t!("Add an AI provider in Settings to have errors explained"))?;
                    ai::set_instructions(&settings.ai_instructions);
                    let question = ai::ErrorQuestion {
                        message: &message,
                        mod_name: mod_name.as_deref(),
                        game_version: game_version.as_deref(),
                        file: excerpt.as_ref().map(|(f, t)| (f.as_str(), t.as_str())),
                    };
                    ai::explain(&provider, &question, &mut |_| {})
                        .map(|m| m.notes)
                        .map_err(|e| tf!("Couldn't get an explanation: {error}", error = e))
                })
                .await
                .unwrap_or_else(|_| Err(t!("Couldn't get an explanation").to_owned()))
            },
            move |result| Message::Explained(key.clone(), result),
        )
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let mut layers = stack![self.page(library, p)];
        if let Some(fix) = &self.fix {
            layers = layers.push(fix_overlay(fix, p));
        }
        if let Some(suggestion) = &self.suggestion {
            layers = layers.push(suggestion_overlay(suggestion, p));
        }
        layers.into()
    }

    fn page<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let lines = tnf!("{count} line in error.log", "{count} lines in error.log", count = self.report.lines);
        let problems = match self.report.problems() {
            0 => t!("None of them look like real problems."),
            n => tnf!("{count} is a real problem", "{count} are real problems", count = n),
        };
        let when = self.modified.map(age).map(|when| tf!(", written {when}", when = when)).unwrap_or_default();
        let summary = tf!("{lines}{when}. {problems}", lines = lines, when = when, problems = problems);
        let action = |label: String, glyph: &'static [u8], message: Message, primary: bool| {
            let fg = if primary { p.on_accent } else { p.on_window };
            button(row![icon(glyph, 16, fg), text(label).size(13).color(c(fg))].spacing(6).align_y(iced::Center))
                .padding([8, 14])
                .on_press(message)
                .style(move |_, s| {
                    if primary {
                        pill(p.accent, p.on_accent, s)
                    } else {
                        pill(p.container_high, p.on_window, s)
                    }
                })
        };
        let mut body = column![].spacing(10);
        let any_problem = self.report.groups.iter().any(|g| g.entries.iter().any(|e| e.kind == Kind::Problem));
        if any_problem {
            body = body.push(text(t!("Problems")).size(16).color(c(p.error)));
            for (g, group) in self.report.groups.iter().enumerate() {
                let shown: Vec<usize> = group
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.kind == Kind::Problem)
                    .map(|(i, _)| i)
                    .collect();
                if shown.is_empty() {
                    continue;
                }
                body = body.push(self.group_card(library, p, g, group, &shown));
            }
        }
        let mut kinds: Vec<Kind> = self
            .report
            .groups
            .iter()
            .flat_map(|g| &g.entries)
            .map(|e| e.kind)
            .filter(|k| *k != Kind::Problem)
            .collect();
        kinds.sort();
        kinds.dedup();
        if !kinds.is_empty() {
            body = body.push(text(t!("Probably harmless")).size(16).color(c(p.on_window)));
            for kind in kinds {
                body = body.push(self.kind_card(p, kind));
            }
        }
        if self.report.groups.is_empty() {
            let why = if self.log.is_file() {
                t!("The game didn't log any errors last time.")
            } else {
                t!("No error.log yet; the game writes it when it runs.")
            };
            body = body.push(
                container(column![text(t!("No errors")).size(18), text(why).size(13).color(c(p.muted))].spacing(6))
                    .padding(18)
                    .width(Fill)
                    .style(move |_| surface(p.container, p.on_window, 28.0)),
            );
        }
        container(
            column![
                row![
                    text(t!("Logs")).size(20),
                    space().width(Fill),
                    action(t!("Find the crashing mod"), icons::WARNING, Message::FindCrash, false),
                    action(t!("Open error.log"), icons::FOLDER, Message::OpenLog, false),
                    action(t!("Refresh"), icons::REFRESH, Message::Refresh, false)
                ]
                .spacing(8)
                .align_y(iced::Center),
                text(summary).size(13).color(c(p.muted)),
                scrollable(body).height(Fill),
            ]
            .spacing(12),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| surface(p.container_low, p.on_window, 28.0))
        .into()
    }

    fn group_card<'a>(&'a self, library: &'a Library, p: &'a Palette, g: usize, group: &'a Group, shown: &[usize]) -> Element<'a, Message> {
        let total: usize = shown.iter().map(|&i| group.entries[i].count).sum();
        let open = self.open_groups.contains(&g);
        let subtitle = if group.is_patch {
            tnf!(
                "{count} error · from your merges and fixes",
                "{count} errors · from your merges and fixes",
                count = total
            )
        } else {
            tnf!(
                "{count} error · {kinds} kind",
                "{count} errors · {kinds} kinds",
                count = total,
                kinds = shown.len()
            )
        };
        let arrow = if open { icons::DOWN_ARROW } else { icons::NEXT };
        let header = button(
            row![
                button(icon(arrow, 14, p.muted))
                    .padding(4)
                    .on_press(Message::ToggleGroup(g))
                    .style(move |_, s| ghost(p.muted, s)),
                if group.is_patch {
                    icon(icons::WARNING, 16, p.warning)
                } else {
                    icon(icons::WARNING, 16, p.error)
                },
                text(group.label.as_str()).size(15),
                space().width(Fill),
                text(subtitle).size(12).color(c(p.muted)),
            ]
            .spacing(10)
            .align_y(iced::Center),
        )
        .width(Fill)
        .padding([8, 12])
        .on_press(Message::ToggleGroup(g))
        .style(move |_, s| pill(p.container, p.on_window, s));
        let mut entries = column![].spacing(6);
        if open {
            for &e in shown {
                entries = entries.push(self.entry_card(library, p, g, e, group, true));
            }
        }
        container(column![header, entries].spacing(6))
            .width(Fill)
            .style(move |_| surface(p.container_low.mix(p.container, 0.5), p.on_window, 28.0))
            .into()
    }

    fn kind_card<'a>(&'a self, p: &'a Palette, kind: Kind) -> Element<'a, Message> {
        let mut rows: Vec<(&Group, &Entry)> = self
            .report
            .groups
            .iter()
            .flat_map(|g| g.entries.iter().filter(move |e| e.kind == kind).map(move |e| (g, e)))
            .collect();
        rows.sort_by_key(|(_, e)| std::cmp::Reverse(e.count));
        let count: usize = rows.iter().map(|(_, e)| e.count).sum();
        let open = self.open.contains(&kind);
        let arrow = if open { icons::DOWN_ARROW } else { icons::NEXT };
        let header = button(
            row![
                button(icon(arrow, 14, p.muted))
                    .padding(4)
                    .on_press(Message::ToggleKind(kind))
                    .style(move |_, s| ghost(p.muted, s)),
                column![text(kind.title()).size(14), text(kind.explanation()).size(12).color(c(p.muted))].width(Fill),
                text(tnf!("{count} line", "{count} lines", count = count)).size(12).color(c(p.muted)),
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .width(Fill)
        .padding([8, 12])
        .on_press(Message::ToggleKind(kind))
        .style(move |_, s| pill(p.container, p.on_window, s));
        let mut list = column![].spacing(4);
        if open {
            for (group, entry) in rows.iter().take(200) {
                let mut detail = vec![group.label.clone()];
                if entry.count > 1 {
                    detail.push(format!("×{}", entry.count));
                }
                detail.extend(entry.reason.clone());
                list = list.push(
                    container(
                        column![
                            text(entry.message.trim()).size(12).font(MONO),
                            text(detail.join(" · ")).size(11).color(c(p.muted))
                        ]
                        .spacing(2),
                    )
                    .padding([6, 12])
                    .width(Fill)
                    .style(move |_| surface(p.container_high, p.on_window, 20.0)),
                );
            }
        }
        container(column![header, list].spacing(4)).width(Fill).into()
    }

    fn entry_card<'a>(&'a self, library: &'a Library, p: &'a Palette, g: usize, e: usize, group: &'a Group, can_fix: bool) -> Element<'a, Message> {
        let entry = &group.entries[e];
        let quantifier = if entry.count > 1 {
            Some(text(format!("×{}", entry.count)).size(11).color(c(p.muted)))
        } else {
            None
        };
        let mut line = row![].spacing(8).align_y(iced::Center);
        if let Some(q) = quantifier {
            line = line.push(q);
        }
        line = line.push(text(entry.message.trim()).size(12).font(MONO).color(c(p.on_window)));
        let mut under = row![].spacing(8);
        if let Some(file) = &entry.file {
            under = under.push(text(file.as_str()).size(11).color(c(p.muted)));
        }
        if let Some(reason) = &entry.reason {
            under = under.push(text(reason.as_str()).size(11).color(c(p.muted)));
        }
        let ask = self.explaining.as_deref() == Some(entry.message.as_str());
        let explain_label = if ask { t!("Asking…") } else { t!("Explain") };
        let mut actions = row![].spacing(4);
        if !ask {
            actions = actions.push(quiet(p, explain_label, icons::AI, Message::Explain(g, e)));
        }
        if can_fix
            && !group.is_patch
            && let Some((category, key)) = self.merge_of(library, g, e)
        {
            if library.merged(&category, &key) {
                actions = actions.push(text(t!("Fixed in the merged patch")).size(12).color(c(p.success)));
            } else {
                actions = actions.push(quiet(p, t!("Fix This Error"), icons::SWAP, Message::FixStart(g, e)));
            }
            actions = actions.push(quiet(p, t!("Edit by Hand"), icons::SWAP, Message::FixByHand(g, e)));
        }
        if let Some(file) = &entry.file {
            let root = group.mod_id.as_deref().and_then(|id| {
                let m = library.state.mods.iter().find(|m| m.id == id)?;
                archive::cached(m.content.as_deref()?)
            });
            if root.is_some_and(|root| root.join(file).is_file()) {
                actions = actions.push(quiet(p, t!("Open"), icons::FOLDER, Message::OpenFile(g, e)));
            }
        }
        actions = actions.push(quiet(p, t!("Suggest"), icons::LINK, Message::SuggestHarmless(g, e)));
        if suggest::unknown_keyword(&entry.message).is_some() {
            actions = actions.push(quiet(p, t!("Suggest a Game Note"), icons::INFO, Message::SuggestNote(g, e)));
        }
        let answer: Element<'a, Message> = match self.answers.get(&entry.message) {
            Some(answer) => container(text(answer.text.as_str()).size(12).color(c(if answer.error { p.error } else { p.on_window })))
                .padding([8, 12])
                .width(Fill)
                .style(move |_| surface(p.container_low, p.on_window, 20.0))
                .into(),
            None => space().height(0).into(),
        };
        container(column![line, under, actions, answer].spacing(6))
            .padding([8, 12])
            .width(Fill)
            .style(move |_| surface(p.container_high, p.on_window, 28.0))
            .into()
    }
}

fn quiet<'a>(p: &'a Palette, label: String, glyph: &'static [u8], message: Message) -> Element<'a, Message> {
    button(row![icon(glyph, 14, p.on_window), text(label).size(12)].spacing(4).align_y(iced::Center))
        .padding([5, 10])
        .on_press(message)
        .style(move |_, s| pill(p.container_low, p.on_window, s))
        .into()
}

/// Asks the AI for a corrected copy of the object; the check is the same one
/// merged objects go through.
fn fix_with_ai(provider: &Provider, target: &Target, message: &str, cancel: &CancelToken, on: &mut dyn FnMut(ai::Progress)) -> Result<Draft, String> {
    let mod_copy = Source {
        label: target.mod_name.clone(),
        file: target.mod_file.clone(),
        text: target.mod_text.clone(),
    };
    let check = |text: &str| merge_dialog::validate(&target.category, &target.key, text);
    let checked = match &target.game {
        Some(game) => ai::repair_checked_cancellable(provider, &target.category, &target.key, game, &mod_copy, message, &check, Some(cancel), on)?,
        None => ai::repair_own_checked_cancellable(provider, &target.category, &target.key, &mod_copy, message, "", &check, Some(cancel), on)?,
    };
    let rejected = match &checked.script {
        Ok(_) => None,
        Err(summary) => {
            let mut reason = summary.clone();
            for problem in &checked.problems {
                if !reason.contains(&problem.message) {
                    reason.push_str("; ");
                    reason.push_str(&problem.message);
                }
            }
            Some(reason)
        }
    };
    let script = checked.script.clone().unwrap_or_else(|_| checked.merged.script.clone());
    Ok(Draft {
        target: target.clone(),
        script,
        notes: checked.merged.notes,
        rejected,
    })
}

fn note_suggestion(library: &Library, group: &Group, entry: &Entry) -> Option<Suggestion> {
    let keyword = suggest::unknown_keyword(&entry.message)?;
    let error = suggest::scrub(&entry.message, &drukhal_core::platform::home_dir().to_string_lossy());
    let version = library.game_version().unwrap_or("unknown").to_owned();
    let mod_name = group.mod_id.as_ref().map(|_| group.label.as_str());
    let suggestion = NoteSuggestion {
        keyword: &keyword,
        error: &error,
        mod_name,
        game_version: &version,
        app_version: drukhal_core::update::CURRENT,
        ai_notes: None,
    };
    Some(Suggestion {
        title: suggestion.title(),
        body: suggestion.body(),
    })
}

fn harmless_suggestion(library: &Library, group: &Group, entry: &Entry) -> Suggestion {
    let pattern = error_log::pattern(&suggest::scrub(&entry.message, &drukhal_core::platform::home_dir().to_string_lossy()));
    let version = library.game_version().unwrap_or("unknown").to_owned();
    let mod_name = group.mod_id.as_ref().map(|_| group.label.as_str());
    let suggestion = HarmlessSuggestion {
        pattern: &pattern,
        mod_name,
        game_version: &version,
        app_version: drukhal_core::update::CURRENT,
    };
    Suggestion {
        title: suggestion.title(),
        body: suggestion.body(),
    }
}

fn open_group_file(library: &Library, group: &Group, entry: &Entry) -> (String, bool) {
    let Some(id) = &group.mod_id else {
        return (t!("This error isn't tied to a mod"), true);
    };
    let Some(m) = library.state.mods.iter().find(|m| m.id == *id) else {
        return (t!("This mod wasn't found"), true);
    };
    let Some(root) = m.content.as_deref().and_then(archive::cached) else {
        return (t!("This mod's files weren't found"), true);
    };
    let Some(file) = &entry.file else {
        return (t!("This error doesn't name a file"), true);
    };
    let Some(path) = drukhal_core::merge::source::contained(&root, file) else {
        return (t!("This error names a file outside the mod"), true);
    };
    if !path.is_file() {
        return (t!("This file isn't there any more"), true);
    }
    match drukhal_core::platform::open(&path.to_string_lossy()) {
        Ok(()) => (String::new(), false),
        Err(e) => (tf!("Could not open the file: {error}", error = e), true),
    }
}

/// The checked script and the fingerprints of both sources, so the patch
/// flags the copy as outdated when the game or the mod changes again.
fn prepare_save(target: &Target, text: &str) -> Result<(String, Vec<Print>), String> {
    let script = merge_dialog::validate(&target.category, &target.key, text)?;
    let mut prints = Vec::new();
    if let Some(game) = &target.game {
        prints.push(Print::new(patch::VANILLA, "Vanilla", &game.file, &game.text));
    }
    prints.push(Print::new(&target.mod_id, &target.mod_name, &target.mod_file, &target.mod_text));
    Ok((script, prints))
}

fn fix_thinking_id() -> iced::widget::Id {
    iced::widget::Id::new("logs-fix-thinking")
}

/// The fix as the AI left it, to correct and save.
fn fix_overlay<'a>(fix: &'a Fix, p: &'a Palette) -> Element<'a, Message> {
    let intro = if fix.target.game.is_some() {
        tf!(
            "{name} replaces {key}, which the game has changed. The fix starts from the game's current version and keeps the mod's changes.",
            name = &fix.target.mod_name,
            key = &fix.target.key
        )
    } else {
        tf!(
            "{name} defines {key} itself, so the game has no version to compare it with. The fix changes only what the error is about.",
            name = &fix.target.mod_name,
            key = &fix.target.key
        )
    };
    let title = if fix.by_hand {
        t!("Edit by Hand")
    } else if fix.working {
        t!("Fix This Error")
    } else if fix.rejected.is_some() {
        t!("Rejected Draft")
    } else {
        t!("Fixed Copy")
    };
    let mut body = column![text(title).size(20)].spacing(8);
    if !fix.by_hand {
        body = body.push(text(intro).size(12).color(c(p.muted)));
    }
    if fix.working {
        body = body.push(text(t!("Asking the AI for a corrected copy…")).size(13).color(c(p.muted)));
    } else {
        if !fix.notes.trim().is_empty() {
            body = body.push(text(fix.notes.as_str()).size(12).color(c(p.muted)));
        }
        if let Some(rejected) = &fix.rejected {
            let message = if fix.accepted {
                tf!(
                    "You chose to use a result that failed validation: {problem}. Check it before saving.",
                    problem = rejected
                )
            } else {
                tf!(
                    "The model's result failed validation: {problem}. It is shown as a draft only. Fix it by hand, use it anyway, or discard it.",
                    problem = rejected
                )
            };
            body = body.push(text(message).size(12).color(c(p.warning)));
        }
        if let Some(error) = &fix.error {
            body = body.push(text(error.as_str()).size(12).color(c(p.error)));
        }
        let editor = code_editor(&fix.editor)
            .on_action(Message::FixEdit)
            .font(MONO)
            .size(12.5)
            .wrapping(iced::widget::text::Wrapping::None)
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
        body = body.push(container(editor).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 20.0)));
    }
    if let Some(thinking) = tool_ui::reasoning_pane(
        p,
        &fix.thinking,
        fix.working,
        fix.stopping,
        fix_thinking_id(),
        t!("AI fix finished"),
        Message::ToggleFixThinking,
        None,
        Message::FixThinkingScrolled,
    ) {
        body = body.push(thinking);
    }
    let buttons: Element<'a, Message> = if fix.working {
        row![
            space().width(Fill),
            button(text(t!("Stop")).size(14))
                .padding([10, 18])
                .on_press(Message::FixStop)
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
            button(text(t!("Close")).size(14))
                .padding([10, 18])
                .on_press(Message::FixClose)
                .style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(8)
        .into()
    } else {
        let mut buttons = row![
            space().width(Fill),
            button(text(t!("Discard")).size(14))
                .padding([10, 18])
                .on_press(Message::FixClose)
                .style(move |_, s| ghost(p.on_window, s)),
        ];
        if fix.rejected.is_some() && !fix.accepted {
            buttons = buttons.push(
                button(text(t!("Use It Anyway")).size(14))
                    .padding([10, 18])
                    .on_press(Message::FixUseAnyway)
                    .style(move |_, s| pill(p.warning, p.on_warning, s)),
            );
        }
        buttons = buttons.push(
            button(text(t!("Save to Merged Patch")).size(14).color(c(p.on_accent)))
                .padding([10, 18])
                .on_press(Message::FixSave)
                .style(move |_, s| pill(p.accent, p.on_accent, s)),
        );
        buttons.spacing(8).into()
    };
    body = body.push(buttons);
    let card = container(body.spacing(12))
        .padding(22)
        .width(760)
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
    .on_press(Message::FixClose);
    stack![scrim, container(opaque(card)).center(Fill)].into()
}

fn suggestion_overlay<'a>(suggestion: &'a Suggestion, p: &'a Palette) -> Element<'a, Message> {
    let card = container(
        column![
            text(t!("Send a Suggestion")).size(20),
            text(t!("This opens GitHub in your browser with the text below filled in. Nothing is sent until you submit it there, and that needs a GitHub account. Check it doesn't contain anything you'd rather keep private.")).size(12).color(c(p.muted)),
            scrollable(container(text(format!("{}\n\n{}", suggestion.title, suggestion.body)).size(11).font(MONO)).padding(12).width(Fill).style(move |_| surface(p.container_low, p.on_window, 20.0))).height(320),
            row![
                space().width(Fill),
                button(text(t!("Cancel")).size(14)).padding([10, 18]).on_press(Message::SuggestClose).style(move |_, s| ghost(p.on_window, s)),
                button(text(t!("Open GitHub")).size(14).color(c(p.on_accent))).padding([10, 18]).on_press(Message::SuggestOpen).style(move |_, s| pill(p.accent, p.on_accent, s)),
            ]
            .spacing(8),
        ]
        .spacing(12),
    )
    .padding(22)
    .width(680)
    .max_height(620)
    .style(move |_| container::Style {
        shadow: Shadow { color: Color::from_rgba(0.0, 0.0, 0.0, 0.45), offset: Vector::new(0.0, 12.0), blur_radius: 40.0 },
        ..surface(p.container_high, p.on_window, 28.0)
    });
    let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
        background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
        ..Default::default()
    }))
    .on_press(Message::SuggestClose);
    stack![scrim, container(opaque(card)).center(Fill)].into()
}

/// How long ago a time was, by days: "today", "3 days ago", "2 months ago".
pub fn age(at: u64) -> String {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH + std::time::Duration::from_secs(at))
        .map_or(0, |d| d.as_secs() / 86_400);
    match days {
        0 => t!("today"),
        1 => t!("yesterday"),
        2..=13 => tnf!("{count} day ago", "{count} days ago", count = days),
        14..=59 => tnf!("{count} week ago", "{count} weeks ago", count = days / 7),
        60..=729 => tnf!("{count} month ago", "{count} months ago", count = days / 30),
        _ => tnf!("{count} year ago", "{count} years ago", count = days / 365),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(game: Option<Source>) -> Target {
        Target {
            category: "common/buildings".into(),
            key: "building_lab".into(),
            mod_id: "mod/ugc_1.mod".into(),
            mod_name: "Better Labs".into(),
            mod_file: "common/buildings/labs.txt".into(),
            mod_text: "building_lab = { cost = { a = 1 } }".into(),
            game,
        }
    }

    #[test]
    fn hand_edit_is_saved_with_the_mods_fingerprint() {
        let (script, prints) = prepare_save(&target(None), "building_lab = { cost = { a = 2 } }").unwrap();

        assert!(script.contains("a = 2"), "{script}");
        assert_eq!(prints.len(), 1);
        assert_eq!(prints[0].mod_id, "mod/ugc_1.mod");
        assert_eq!(prints[0].file, "common/buildings/labs.txt");
    }

    #[test]
    fn hand_edit_over_a_game_object_also_fingerprints_the_game() {
        let game = Source {
            label: "Vanilla".into(),
            file: "common/buildings/00_buildings.txt".into(),
            text: "building_lab = { cost = { a = 0 } }".into(),
        };

        let (_, prints) = prepare_save(&target(Some(game)), "building_lab = { cost = { a = 2 } }").unwrap();

        assert_eq!(
            prints.iter().map(|p| p.mod_id.as_str()).collect::<Vec<_>>(),
            vec![patch::VANILLA, "mod/ugc_1.mod"]
        );
    }

    #[test]
    fn a_late_ai_answer_does_not_replace_a_hand_edit_opened_after_it() {
        let by_hand = Fix {
            target: target(None),
            editor: code_editor::Content::with_text("building_lab = { cost = { a = 2 } }"),
            notes: String::new(),
            rejected: None,
            working: false,
            stopping: false,
            error: None,
            accepted: false,
            by_hand: true,
            run: 2,
            thinking: AiThinking::default(),
        };

        assert!(!is_current(Some(&by_hand), 1));
        assert!(is_current(Some(&by_hand), 2));
        assert!(!is_current(None, 2));
    }

    #[test]
    fn hand_edit_that_breaks_the_object_is_refused() {
        let err = prepare_save(&target(None), "building_lab = { cost = { a = 1 } cost = { a = 2 } }").unwrap_err();

        assert!(err.contains("`cost`"), "{err}");
    }
}
