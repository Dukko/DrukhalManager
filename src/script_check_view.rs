//! Script Check: effects, triggers and scopes enabled mods use that this
//! version of Stellaris doesn't have, events they fire that nothing defines,
//! and files the game can't read because of a byte-order mark. The game
//! skips them without saying so, so the features they belong to quietly stop
//! working.
//!
//! Findings are grouped by mod, with a row per object or file. Each object
//! can be fixed with AI or by hand and saved to the merged patch; BOM files
//! can be saved without theirs, and the AI can write a bug report for the
//! mod's author.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use drukhal_core::diff::{self, Diff};
use drukhal_core::merge::ai::{self, CancelToken};
use drukhal_core::merge::base_game;
use drukhal_core::merge::file_merge;
use drukhal_core::merge::patch::{self, Print, VANILLA};
use drukhal_core::merge::scan::Analysis;
use drukhal_core::merge::script_check::{self, Context, Ctx, Finding, Known, Problem};
use drukhal_core::merge::script_impact::{self, ImpactFinding, ImpactKind, ImpactReport, ImpactSeverity};
use drukhal_core::merge::source::{self, Source};
use drukhal_core::merge_dialog;
use drukhal_core::paradox::error_log;
use drukhal_core::paradox::script_docs::{self, Docs};
use iced::futures::SinkExt;
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, text_editor, text_input};
use iced::{Background, Border, Color, Element, Fill, Task};

use crate::clausewitz_highlight::{self, ClausewitzHighlighter, ClausewitzSettings};
use crate::code_editor::{self, code_editor};
use crate::conflicts_view::{clamp_top, counterpart, rebuilt};
use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, alpha, c, chip, filled_chip, filter_chip, ghost, icon, icons, pill, segment, segment_track, surface};
use crate::tool_ui::{self, AiThinking, banner, note, placeholder};

/// One object of one mod with its findings.
#[derive(Debug, Clone)]
pub struct ObjectGroup {
    pub position: usize,
    pub category: String,
    pub key: String,
    pub file: String,
    pub findings: Vec<Finding>,
    /// Nothing in the game or the enabled mods calls this object, so fixing
    /// it is optional.
    pub unused: bool,
}

/// Everything found in one mod.
#[derive(Debug, Default)]
pub struct ModGroup {
    pub position: usize,
    /// Objects with something to fix.
    pub objects: Vec<ObjectGroup>,
    /// Objects nothing calls.
    pub dead: Vec<ObjectGroup>,
    /// Files that start with a byte-order mark the game can't read.
    pub boms: Vec<Finding>,
    /// Findings outside an object, by file and line.
    pub loose: Vec<Finding>,
    /// Names vanilla uses as plain settings elsewhere, so they may be fine.
    pub less: Vec<Finding>,
    /// Names that look like another mod's, which isn't installed.
    pub elsewhere: Vec<Finding>,
}

impl ModGroup {
    fn empty(&self) -> bool {
        self.objects.is_empty() && self.dead.is_empty() && self.boms.is_empty() && self.loose.is_empty() && self.less.is_empty() && self.elsewhere.is_empty()
    }

    /// Whether anything here has an effect in game, so the mod comes first.
    fn live(&self) -> bool {
        !self.objects.is_empty() || !self.boms.is_empty() || !self.loose.is_empty()
    }

    /// The findings worth telling a mod's author about.
    fn reportable(&self) -> Vec<Finding> {
        let mut findings = Vec::new();
        for object in &self.objects {
            findings.extend(object.findings.iter().filter(|f| !f.unused).cloned());
        }
        findings.extend(self.boms.iter().cloned());
        findings.extend(self.loose.iter().cloned());
        findings
    }
}

/// Keys in the settings' ignore set that belong to this tool. Other tools'
/// ignores must never hide script findings.
const IGNORE_PREFIX: &str = "script-check:";

fn ignore_key(parts: &[&str]) -> String {
    let mut key = String::from(IGNORE_PREFIX);
    for part in parts {
        key.push(':');
        key.push_str(part);
    }
    key
}

/// Ignores keys identify a mod by its descriptor id, not by load position.
fn mod_ignore_key(id: &str) -> String {
    ignore_key(&["mod", id])
}

fn object_ignore_key(id: &str, category: &str, key: &str) -> String {
    ignore_key(&["object", id, category, key])
}

fn finding_ignore_key(id: &str, finding: &Finding) -> String {
    ignore_key(&["finding", id, &finding.file, &finding.line.to_string(), &finding.name])
}

fn is_ignored(library: &Library, key: &str) -> bool {
    library.settings.ignored.contains(key)
}

fn finding_is_fixed(library: &Library, f: &Finding) -> bool {
    f.object.as_ref().is_some_and(|(cat, key)| library.merged(cat, key)) || library.merged_file(&f.file)
}

fn object_is_fixed(library: &Library, object: &ObjectGroup) -> bool {
    library.merged(&object.category, &object.key) || library.merged_file(&object.file)
}

/// What the check produced, from one scan.
pub struct Data {
    pub revision: u64,
    pub names: Vec<String>,
    pub ids: Vec<String>,
    pub roots: Vec<Option<PathBuf>>,
    pub game_dir: PathBuf,
    pub docs_outdated: bool,
    pub findings: Vec<Finding>,
    pub groups: Vec<ModGroup>,
    context: Arc<Context>,
    known: Arc<Known>,
    docs: Arc<Docs>,
}

impl std::fmt::Debug for Data {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Data")
            .field("findings", &self.findings.len())
            .field("mods", &self.groups.len())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Check,
    Impact,
}

/// An item opened from the Script Check sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Object(usize, usize),
    Dead(usize, usize),
    Loose(usize, usize),
    Elsewhere(usize, usize),
    Less(usize, usize),
}

struct EditableItem {
    position: usize,
    /// `Some((category, key))` when the finding belongs to an object.
    object: Option<(String, String)>,
    file: String,
    title: String,
    subtitle: String,
    findings: Vec<Finding>,
    ignore_key: String,
    context_note: Option<String>,
}

pub struct State {
    tab: Tab,
    last_analysis: Option<Arc<Analysis>>,
    impact_report: Option<Arc<ImpactReport>>,
    impact_loading: bool,
    impact_run: u64,
    impact_filter: Option<ImpactKind>,
    impact_show_ignored: bool,
    impact_expanded_groups: HashSet<String>,
    impact_expanded_findings: HashSet<String>,
    open_conflict: Option<(String, String, Option<String>)>,
    data: Option<Arc<Data>>,
    loading: bool,
    search: String,
    /// The open item in the sidebar.
    open: Option<Target>,
    /// Whether `mod_text` holds an extracted object (`true`) or the whole file (`false`).
    open_is_object: bool,
    /// The open object's mod copy, read when it was opened.
    mod_text: Option<String>,
    /// Read-only buffer for the open object's mod copy.
    mod_pane: Option<code_editor::Content>,
    /// 0-based line indices inside the extracted mod copy that have findings.
    finding_lines: Vec<usize>,
    /// 0-based line index inside the extracted mod copy for each finding in the open object.
    finding_line_for: Vec<Option<usize>>,
    /// Index into `finding_lines` for the currently focused issue.
    finding_cursor: Option<usize>,
    review: Option<Review>,
    /// The object whose fix is running, so a slow result doesn't land on
    /// another object opened meanwhile.
    fixing: Option<Target>,
    fix_run: u64,
    ai_thinking: AiThinking,
    /// The token the running fix listens to, for the Stop button.
    cancel: Option<CancelToken>,
    stopping: bool,
    report: Option<ReportSheet>,
    /// The token the bug report listens to.
    report_cancel: Option<CancelToken>,
    error: Option<String>,
    busy: bool,
    show_dead: bool,
    show_elsewhere: bool,
    show_less: bool,
    /// Show the collapsible Addressed section (fixed and ignored items) at the bottom of the list.
    show_addressed: bool,
}

/// An editable fixed copy, next to the mod's own.
struct Review {
    content: code_editor::Content,
    diff: Diff,
    change: Option<usize>,
    notes: String,
    problem: Option<String>,
    /// The player has explicitly accepted a result validation rejected.
    confirmed: bool,
}

impl Review {
    fn new(script: &str, mod_text: &str, notes: String, problem: Option<String>) -> Self {
        Self {
            content: code_editor::Content::with_text(script),
            diff: diff::lines(script, mod_text, true),
            change: None,
            notes,
            problem,
            confirmed: false,
        }
    }

    fn take_hunk(&mut self, mod_text: &str, hunk_idx: usize) -> Option<()> {
        let hunk = self.diff.hunks.get(hunk_idx)?;
        let taken = diff::take(&self.content.text(), mod_text, hunk);
        self.content = rebuilt(&self.content, &taken);
        self.diff = diff::lines(&self.content.text(), mod_text, true);
        self.change = (!self.diff.hunks.is_empty()).then(|| hunk_idx.min(self.diff.hunks.len() - 1));
        Some(())
    }
}

/// A bug report the AI wrote, while it arrives and once it has.
struct ReportSheet {
    name: String,
    text: String,
    running: bool,
    stopping: bool,
    error: Option<String>,
    cancel: Option<CancelToken>,
    thinking: AiThinking,
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Result<Arc<Data>, String>),
    Search(String),
    Open(Target),
    StepObject(isize),
    StepFinding(isize),
    JumpFinding(usize),
    Close,
    FixAi,
    FixStream(u64, ai::Progress),
    FixDone(u64, Result<FixResult, String>),
    StopFix,
    ToggleThinking,
    ThinkingScrolled(bool),
    /// Save a result that validation rejected, after the player asks for it.
    UseAnyway,
    Edit,
    Discard,
    EditorAction(text_editor::Action),
    ModPaneAction(text_editor::Action),
    StepChange(isize),
    TakeChange,
    InlineHunkAction(usize),
    Save,
    SaveBom(usize, String),
    ToggleDead,
    ToggleElsewhere,
    ToggleLess,
    Report(usize),
    ReportStream(u64, ai::Progress),
    ReportDone(u64, Result<String, String>),
    StopReport,
    ToggleReportThinking,
    ReportThinkingScrolled(bool),
    CopyReport,
    CloseReport,
    /// Hide one finding or a whole mod for this scan, remembering the choice.
    Ignore(String),
    /// Show a finding or mod again.
    Unignore(String),
    /// Show or hide the Addressed section (fixed and ignored items).
    ToggleAddressed,
    SwitchTab(Tab),
    RunImpact,
    ImpactLoaded(u64, Arc<ImpactReport>),
    ImpactFilter(Option<ImpactKind>),
    ImpactToggleIgnored,
    ImpactToggleGroup(String),
    ImpactToggleFinding(String),
    ImpactOpenConflict(String, String, Option<String>),
}

#[derive(Debug, Clone)]
pub struct FixResult {
    script: String,
    notes: String,
    problem: Option<String>,
}

pub type Notice = Option<(String, bool)>;

impl State {
    pub fn new() -> Self {
        Self {
            tab: Tab::Check,
            last_analysis: None,
            impact_report: None,
            impact_loading: false,
            impact_run: 0,
            impact_filter: None,
            impact_show_ignored: false,
            impact_expanded_groups: HashSet::new(),
            impact_expanded_findings: HashSet::new(),
            open_conflict: None,
            data: None,
            loading: false,
            search: String::new(),
            open: None,
            open_is_object: false,
            mod_text: None,
            mod_pane: None,
            finding_lines: Vec::new(),
            finding_line_for: Vec::new(),
            finding_cursor: None,
            review: None,
            fixing: None,
            fix_run: 0,
            ai_thinking: AiThinking::default(),
            cancel: None,
            stopping: false,
            report: None,
            report_cancel: None,
            error: None,
            busy: false,
            show_dead: false,
            show_elsewhere: false,
            show_less: false,
            show_addressed: false,
        }
    }

    pub fn reset(&mut self) {
        self.last_analysis = None;
        self.impact_report = None;
        self.impact_loading = false;
        self.impact_run = self.impact_run.wrapping_add(1);
        self.impact_expanded_groups.clear();
        self.impact_expanded_findings.clear();
        self.open_conflict = None;
        self.data = None;
        self.loading = false;
        self.search.clear();
        self.open = None;
        self.open_is_object = false;
        self.mod_text = None;
        self.mod_pane = None;
        self.finding_lines.clear();
        self.finding_line_for.clear();
        self.finding_cursor = None;
        self.review = None;
        self.fixing = None;
        self.fix_run = self.fix_run.wrapping_add(1);
        self.ai_thinking.clear();
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        self.cancel = None;
        self.stopping = false;
        self.report = None;
        if let Some(cancel) = &self.report_cancel {
            cancel.cancel();
        }
        self.report_cancel = None;
        self.error = None;
        self.busy = false;
        self.show_addressed = false;
    }

    /// Closes a bug report left open over the page.
    pub fn close_sheet(&mut self) {
        if let Some(cancel) = self.report_cancel.take() {
            cancel.cancel();
        }
        self.report = None;
    }

    /// Number of unignored live script problems from the last scan, if scanned.
    pub fn issue_count(&self, library: &Library) -> Option<usize> {
        let data = self.data.as_ref()?;
        let mut count = 0;
        for group in &data.groups {
            let Some(mod_id) = data.ids.get(group.position).map(String::as_str) else {
                continue;
            };
            if is_ignored(library, &mod_ignore_key(mod_id)) {
                continue;
            }
            for object in &group.objects {
                if !is_ignored(library, &object_ignore_key(mod_id, &object.category, &object.key)) && !object_is_fixed(library, object) {
                    count += object.findings.iter().filter(|f| !f.unused).count();
                }
            }
            for f in &group.boms {
                if !is_ignored(library, &finding_ignore_key(mod_id, f)) && !library.merged_file(&f.file) {
                    count += 1;
                }
            }
            for f in &group.loose {
                if !is_ignored(library, &finding_ignore_key(mod_id, f)) && !finding_is_fixed(library, f) {
                    count += 1;
                }
            }
        }
        Some(count)
    }

    /// Takes a pending jump request to open an object or Tier-1 file conflict in the queue.
    pub fn take_open_conflict(&mut self) -> Option<(String, String, Option<String>)> {
        self.open_conflict.take()
    }

    /// Count of unignored override impact findings from the last impact scan.
    pub fn impact_count(&self, ignored: &BTreeSet<String>) -> Option<usize> {
        self.impact_report.as_ref().map(|r| r.active_count(ignored))
    }

    /// Checks the enabled mods' scripts in the background, once per scan.
    pub fn load(&mut self, library: &mut Library, analysis: &Arc<Analysis>) -> Task<Message> {
        self.last_analysis = Some(analysis.clone());
        if self.loading || self.data.as_ref().is_some_and(|d| d.revision == analysis.revision) {
            return Task::none();
        }
        self.loading = true;
        let analysis = analysis.clone();
        let user_dir = library.user_dir.clone();
        let game = library.game.clone();
        let patch = library.patch_target().root(&library.user_dir);
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || build(&analysis, &user_dir, game.as_ref(), patch.as_path()))
                    .await
                    .ok()
            },
            |data| Message::Loaded(data.unwrap_or_else(|| Err(t!("The script check failed"))).map(Arc::new)),
        )
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Notice) {
        let mut notice = None;
        let task = match message {
            Message::Loaded(result) => {
                self.loading = false;
                self.open = None;
                self.open_is_object = false;
                self.mod_text = None;
                self.mod_pane = None;
                self.finding_lines.clear();
                self.finding_line_for.clear();
                self.finding_cursor = None;
                self.review = None;
                self.fixing = None;
                self.fix_run = self.fix_run.wrapping_add(1);
                self.ai_thinking.clear();
                self.error = None;
                match result {
                    Ok(data) => self.data = Some(data),
                    Err(e) => {
                        self.data = None;
                        self.error = Some(e);
                    }
                }
                Task::none()
            }
            Message::Search(query) => {
                self.search = query;
                Task::none()
            }
            Message::Open(target) => {
                self.open_target(target);
                Task::none()
            }
            Message::StepObject(by) => {
                let visible = self.visible_targets(library);
                let current = self.open.and_then(|open| visible.iter().position(|&item| item == open));
                if let Some(target) = step_change(current, visible.len(), by).and_then(|idx| visible.get(idx).copied()) {
                    self.open_target(target);
                }
                Task::none()
            }
            Message::StepFinding(by) => {
                if let Some(next) = step_change(self.finding_cursor, self.finding_lines.len(), by) {
                    self.focus_finding(next);
                }
                Task::none()
            }
            Message::JumpFinding(line) => {
                if let Some(idx) = self.finding_lines.iter().position(|&l| l == line) {
                    self.focus_finding(idx);
                } else {
                    let target = line.saturating_sub(3);
                    if let Some(mod_pane) = &mut self.mod_pane {
                        mod_pane.scroll_to_line(target);
                    }
                    if let Some(review) = &mut self.review {
                        review.content.scroll_to_line(target);
                    }
                }
                Task::none()
            }
            Message::Close => {
                self.open = None;
                self.open_is_object = false;
                self.mod_text = None;
                self.mod_pane = None;
                self.finding_lines.clear();
                self.finding_line_for.clear();
                self.finding_cursor = None;
                self.review = None;
                self.error = None;
                self.ai_thinking.clear();
                Task::none()
            }
            Message::Edit => {
                notice = self.edit_by_hand();
                Task::none()
            }
            Message::FixAi => self.fix_ai(library),
            Message::FixStream(run, progress) => {
                if run == self.fix_run && self.fixing == self.open {
                    self.ai_thinking.push(progress);
                    if self.ai_thinking.expanded && !self.ai_thinking.detached {
                        return (tool_ui::snap_to_end(thinking_id()), None);
                    }
                }
                Task::none()
            }
            Message::FixDone(run, result) => {
                if run != self.fix_run {
                    return (Task::none(), None);
                }
                self.busy = false;
                let cancelled = self.cancel.as_ref().is_some_and(CancelToken::is_cancelled);
                self.cancel = None;
                self.stopping = false;
                let fixing = self.fixing.take();
                if fixing != self.open {
                    return (Task::none(), None);
                }
                if cancelled {
                    self.error = Some(t!("Fix stopped"));
                    return (Task::none(), None);
                }
                match result {
                    Ok(fixed) => {
                        self.error = None;
                        let mod_str = self.mod_text.as_deref().unwrap_or_default();
                        let mut review = Review::new(&fixed.script, mod_str, fixed.notes, fixed.problem);
                        if let Some(first) = review.diff.hunks.first() {
                            review.change = Some(0);
                            review.content.scroll_to_line(first.left.start.saturating_sub(3));
                            if let Some(mod_pane) = &mut self.mod_pane {
                                follow(&review.diff.rows, true, &review.content, mod_pane);
                            }
                        }
                        self.review = Some(review);
                    }
                    Err(e) => self.error = Some(e),
                }
                Task::none()
            }
            Message::StopFix => {
                if let Some(cancel) = &self.cancel {
                    cancel.cancel();
                    self.stopping = true;
                    notice = Some((t!("Stopping the fix…"), false));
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
                if let Some(review) = &mut self.review
                    && review.problem.is_some()
                {
                    review.confirmed = true;
                }
                Task::none()
            }
            Message::Discard => {
                self.review = None;
                self.error = None;
                self.ai_thinking.clear();
                Task::none()
            }
            Message::EditorAction(action) => {
                if let Some(review) = &mut self.review {
                    let edits = action.is_edit();
                    let before = review.content.scroll_top();
                    review.content.perform(action);
                    if edits && let Some(mod_text) = &self.mod_text {
                        review.diff = diff::lines(&review.content.text(), mod_text, true);
                        review.change = review.change.filter(|&c| c < review.diff.hunks.len());
                    }
                    let after = review.content.scroll_top();
                    let scrolled = matches!((before, after), (Some(a), Some(b)) if (a - b).abs() > f32::EPSILON);
                    if (edits || scrolled)
                        && let Some(mod_pane) = &mut self.mod_pane
                    {
                        follow(&review.diff.rows, true, &review.content, mod_pane);
                    }
                }
                Task::none()
            }
            Message::ModPaneAction(action) => {
                if action.is_edit() {
                    return (Task::none(), None);
                }
                if let Some(mod_pane) = &mut self.mod_pane {
                    let before = mod_pane.scroll_top();
                    mod_pane.perform(action);
                    let after = mod_pane.scroll_top();
                    if matches!((before, after), (Some(a), Some(b)) if (a - b).abs() > f32::EPSILON)
                        && let Some(review) = &mut self.review
                    {
                        follow(&review.diff.rows, false, mod_pane, &mut review.content);
                    }
                }
                Task::none()
            }
            Message::StepChange(by) => {
                if let Some(review) = &mut self.review {
                    review.change = step_change(review.change, review.diff.hunks.len(), by);
                    if let Some(line) = review.change.and_then(|c| review.diff.hunks.get(c)).map(|h| h.left.start.saturating_sub(3)) {
                        review.content.scroll_to_line(line);
                        if let Some(mod_pane) = &mut self.mod_pane {
                            follow(&review.diff.rows, true, &review.content, mod_pane);
                        }
                    }
                }
                Task::none()
            }
            Message::TakeChange => {
                if let (Some(review), Some(mod_text)) = (&mut self.review, &self.mod_text)
                    && let Some(hunk) = review.change
                    && review.take_hunk(mod_text, hunk).is_some()
                    && let Some(mod_pane) = &mut self.mod_pane
                {
                    follow(&review.diff.rows, true, &review.content, mod_pane);
                }
                Task::none()
            }
            Message::InlineHunkAction(line) => {
                if let (Some(review), Some(mod_text)) = (&mut self.review, &self.mod_text)
                    && let Some(hunk) = review.diff.hunks.iter().position(|h| h.right.contains(&line))
                    && review.take_hunk(mod_text, hunk).is_some()
                    && let Some(mod_pane) = &mut self.mod_pane
                {
                    follow(&review.diff.rows, true, &review.content, mod_pane);
                }
                Task::none()
            }
            Message::Save => {
                notice = self.save(library);
                Task::none()
            }
            Message::SaveBom(position, file) => {
                notice = self.save_bom(library, position, &file);
                Task::none()
            }
            Message::ToggleDead => {
                self.show_dead = !self.show_dead;
                Task::none()
            }
            Message::ToggleElsewhere => {
                self.show_elsewhere = !self.show_elsewhere;
                Task::none()
            }
            Message::ToggleLess => {
                self.show_less = !self.show_less;
                Task::none()
            }
            Message::ToggleAddressed => {
                self.show_addressed = !self.show_addressed;
                Task::none()
            }
            Message::Ignore(key) => {
                notice = library.ignore(Some(key), None).err().map(|e| (e, true));
                Task::none()
            }
            Message::Unignore(key) => {
                notice = library.unignore(Some(&key), None).err().map(|e| (e, true));
                Task::none()
            }
            Message::SwitchTab(tab) => {
                self.tab = tab;
                Task::none()
            }
            Message::RunImpact => {
                let Some(analysis) = self.last_analysis.clone() else {
                    return (Task::none(), Some((t!("Scan conflicts first before running Override Impact."), true)));
                };
                if self.impact_loading {
                    return (Task::none(), None);
                }
                self.impact_loading = true;
                self.impact_run = self.impact_run.wrapping_add(1);
                let run = self.impact_run;
                let game_dir = library.game.as_ref().map(|g| g.dir.clone());
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || script_impact::analyze(&analysis, game_dir.as_deref()))
                            .await
                            .ok()
                    },
                    move |res| match res {
                        Some(report) => Message::ImpactLoaded(run, Arc::new(report)),
                        None => Message::ImpactLoaded(
                            run,
                            Arc::new(ImpactReport {
                                scanned_files: 0,
                                total_findings: 0,
                                truncated: false,
                                counts_by_kind: [0; 4],
                                groups: Vec::new(),
                                findings: Vec::new(),
                            }),
                        ),
                    },
                )
            }
            Message::ImpactLoaded(run, report) => {
                if run == self.impact_run {
                    self.impact_loading = false;
                    self.impact_report = Some(report);
                }
                Task::none()
            }
            Message::ImpactFilter(kind) => {
                self.impact_filter = if self.impact_filter == kind { None } else { kind };
                Task::none()
            }
            Message::ImpactToggleIgnored => {
                self.impact_show_ignored = !self.impact_show_ignored;
                Task::none()
            }
            Message::ImpactToggleGroup(key) => {
                if !self.impact_expanded_groups.remove(&key) {
                    self.impact_expanded_groups.insert(key);
                }
                Task::none()
            }
            Message::ImpactToggleFinding(id) => {
                if !self.impact_expanded_findings.remove(&id) {
                    self.impact_expanded_findings.insert(id);
                }
                Task::none()
            }
            Message::ImpactOpenConflict(cat, key, file) => {
                self.open_conflict = Some((cat, key, file));
                Task::none()
            }
            Message::Report(group) => self.report(library, group),
            Message::ReportStream(run, progress) => {
                if let Some(sheet) = &mut self.report
                    && sheet.thinking.run == run
                {
                    sheet.thinking.push(progress);
                    if sheet.thinking.expanded && !sheet.thinking.detached {
                        return (tool_ui::snap_to_end(report_thinking_id()), None);
                    }
                }
                Task::none()
            }
            Message::ReportDone(run, result) => {
                if self.report.as_ref().is_none_or(|sheet| sheet.thinking.run != run) {
                    return (Task::none(), None);
                }
                let cancelled = self.report_cancel.as_ref().is_some_and(CancelToken::is_cancelled);
                self.report_cancel = None;
                if let Some(sheet) = &mut self.report {
                    sheet.running = false;
                    sheet.stopping = false;
                    if cancelled {
                        sheet.error = Some(t!("Report stopped"));
                    } else {
                        match result {
                            Ok(text) => sheet.text = text,
                            Err(e) => sheet.error = Some(e),
                        }
                    }
                }
                Task::none()
            }
            Message::StopReport => {
                if let Some(cancel) = &self.report_cancel {
                    cancel.cancel();
                    if let Some(sheet) = &mut self.report {
                        sheet.stopping = true;
                    }
                    notice = Some((t!("Stopping the report…"), false));
                }
                Task::none()
            }
            Message::ToggleReportThinking => {
                if let Some(sheet) = &mut self.report {
                    sheet.thinking.expanded = !sheet.thinking.expanded;
                    if sheet.thinking.expanded {
                        sheet.thinking.detached = false;
                        return (tool_ui::snap_to_end(report_thinking_id()), None);
                    }
                }
                Task::none()
            }
            Message::ReportThinkingScrolled(at_end) => {
                if let Some(sheet) = &mut self.report {
                    sheet.thinking.detached = !at_end;
                }
                Task::none()
            }
            Message::CopyReport => {
                if let Some(sheet) = &self.report
                    && !sheet.text.trim().is_empty()
                {
                    notice = Some((t!("Copied the bug report to the clipboard"), false));
                    return (iced::clipboard::write(sheet.text.clone()), notice);
                }
                Task::none()
            }
            Message::CloseReport => {
                if let Some(cancel) = self.report_cancel.take() {
                    cancel.cancel();
                }
                self.report = None;
                Task::none()
            }
        };
        (task, notice)
    }

    fn open_object(&self) -> Option<(&Data, &ModGroup, &ObjectGroup)> {
        let data = self.data.as_deref()?;
        match self.open? {
            Target::Object(group, object) => {
                let group = data.groups.get(group)?;
                Some((data, group, group.objects.get(object)?))
            }
            Target::Dead(group, object) => {
                let group = data.groups.get(group)?;
                Some((data, group, group.dead.get(object)?))
            }
            _ => None,
        }
    }

    fn open_finding(&self) -> Option<(&Data, &ModGroup, &Finding)> {
        let data = self.data.as_deref()?;
        match self.open? {
            Target::Loose(group, idx) => {
                let group = data.groups.get(group)?;
                Some((data, group, group.loose.get(idx)?))
            }
            Target::Elsewhere(group, idx) => {
                let group = data.groups.get(group)?;
                Some((data, group, group.elsewhere.get(idx)?))
            }
            Target::Less(group, idx) => {
                let group = data.groups.get(group)?;
                Some((data, group, group.less.get(idx)?))
            }
            _ => None,
        }
    }

    fn open_editable(&self) -> Option<(&Data, EditableItem)> {
        let target = self.open?;
        if let Some((data, group, object)) = self.open_object() {
            let mod_id = data.ids.get(group.position).map_or("", String::as_str);
            let context_note = matches!(target, Target::Dead(..))
                .then(|| t!("Nothing in the game or your enabled mods calls this object, so these problems shouldn't run in game."));
            return Some((
                data,
                EditableItem {
                    position: object.position,
                    object: Some((object.category.clone(), object.key.clone())),
                    file: object.file.clone(),
                    title: object.key.clone(),
                    subtitle: object.category.clone(),
                    findings: object.findings.clone(),
                    ignore_key: object_ignore_key(mod_id, &object.category, &object.key),
                    context_note,
                },
            ));
        }
        let (data, group, finding) = self.open_finding()?;
        let mod_id = data.ids.get(group.position).map_or("", String::as_str);
        let (subtitle, title) = match &finding.object {
            Some((cat, key)) => (cat.clone(), key.clone()),
            None => (finding.file.clone(), finding.name.clone()),
        };
        let context_note = match target {
            Target::Elsewhere(..) => Some(t!("This name looks like a call to something from another mod that isn't enabled.")),
            Target::Less(..) => Some(t!("Stellaris uses this key in another kind of block, so this check is less certain.")),
            _ => None,
        };
        Some((
            data,
            EditableItem {
                position: finding.mod_position,
                object: finding.object.clone(),
                file: finding.file.clone(),
                title,
                subtitle,
                findings: vec![finding.clone()],
                ignore_key: finding_ignore_key(mod_id, finding),
                context_note,
            },
        ))
    }

    fn open_target(&mut self, target: Target) {
        self.open = Some(target);
        self.open_is_object = false;
        self.mod_text = None;
        self.mod_pane = None;
        self.finding_lines.clear();
        self.finding_line_for.clear();
        self.finding_cursor = None;
        self.review = None;
        self.error = None;
        if self.fixing != self.open {
            self.ai_thinking.clear();
        }
        if let Some((data, item)) = self.open_editable()
            && let Some(copy) = read_item_copy_with_lines(data, &item)
        {
            self.open_is_object = copy.is_object;
            self.mod_pane = Some(code_editor::Content::with_text(&copy.text));
            self.mod_text = Some(copy.text);
            self.finding_line_for = copy.line_map;
            self.finding_lines = copy.lines;
            if !self.finding_lines.is_empty() {
                self.focus_finding(0);
            }
        }
    }

    fn focus_finding(&mut self, index: usize) {
        let Some(&line) = self.finding_lines.get(index) else {
            return;
        };
        self.finding_cursor = Some(index);
        let target = line.saturating_sub(3);
        if let Some(mod_pane) = &mut self.mod_pane {
            mod_pane.scroll_to_line(target);
            if let Some(review) = &mut self.review {
                if let Some(mapped) = counterpart(&review.diff.rows, false, line) {
                    review.content.scroll_to_line(mapped.saturating_sub(3));
                } else {
                    review.content.scroll_to_line(target);
                }
            }
        }
    }

    fn visible_targets(&self, library: &Library) -> Vec<Target> {
        let Some(data) = &self.data else {
            return Vec::new();
        };
        let query = self.search.trim().to_lowercase();
        let matches = |haystack: &str| query.is_empty() || haystack.to_lowercase().contains(&query);
        let mut active = Vec::new();
        let mut addressed = Vec::new();
        for (gi, group) in data.groups.iter().enumerate() {
            if group.empty() {
                continue;
            }
            let mod_name = data.names.get(group.position).map_or("", String::as_str);
            let mod_id = data.ids.get(group.position).map_or("", String::as_str);
            let mod_ignored = is_ignored(library, &mod_ignore_key(mod_id));
            let mod_matches = matches(mod_name);
            if !mod_matches
                && !group.objects.iter().any(|o| matches(&o.key) || matches(&o.category) || matches(&o.file))
                && !group.boms.iter().any(|f| matches(&f.file))
                && !group.loose.iter().any(|f| matches(&f.file) || matches(&f.name))
                && !group.dead.iter().any(|o| matches(&o.key) || matches(&o.category) || matches(&o.file))
                && !group.elsewhere.iter().any(|f| matches(&f.file) || matches(&f.name))
                && !group.less.iter().any(|f| matches(&f.file) || matches(&f.name))
            {
                continue;
            }
            for (oi, object) in group.objects.iter().enumerate() {
                if !(mod_matches || matches(&object.key) || matches(&object.category) || matches(&object.file)) {
                    continue;
                }
                let is_done = mod_ignored || is_ignored(library, &object_ignore_key(mod_id, &object.category, &object.key)) || object_is_fixed(library, object);
                if is_done {
                    addressed.push(Target::Object(gi, oi));
                } else {
                    active.push(Target::Object(gi, oi));
                }
            }
            for (li, f) in group.loose.iter().enumerate() {
                if !(mod_matches || matches(&f.file) || matches(&f.name)) {
                    continue;
                }
                let is_done = mod_ignored || is_ignored(library, &finding_ignore_key(mod_id, f)) || finding_is_fixed(library, f);
                if is_done {
                    addressed.push(Target::Loose(gi, li));
                } else {
                    active.push(Target::Loose(gi, li));
                }
            }
            for (di, object) in group.dead.iter().enumerate() {
                if !(mod_matches || matches(&object.key) || matches(&object.category) || matches(&object.file)) {
                    continue;
                }
                let is_done = mod_ignored || is_ignored(library, &object_ignore_key(mod_id, &object.category, &object.key)) || object_is_fixed(library, object);
                if is_done {
                    addressed.push(Target::Dead(gi, di));
                } else if self.show_dead {
                    active.push(Target::Dead(gi, di));
                }
            }
            for (ei, f) in group.elsewhere.iter().enumerate() {
                if !(mod_matches || matches(&f.file) || matches(&f.name)) {
                    continue;
                }
                let is_done = mod_ignored || is_ignored(library, &finding_ignore_key(mod_id, f)) || finding_is_fixed(library, f);
                if is_done {
                    addressed.push(Target::Elsewhere(gi, ei));
                } else if self.show_elsewhere {
                    active.push(Target::Elsewhere(gi, ei));
                }
            }
            for (si, f) in group.less.iter().enumerate() {
                if !(mod_matches || matches(&f.file) || matches(&f.name)) {
                    continue;
                }
                let is_done = mod_ignored || is_ignored(library, &finding_ignore_key(mod_id, f)) || finding_is_fixed(library, f);
                if is_done {
                    addressed.push(Target::Less(gi, si));
                } else if self.show_less {
                    active.push(Target::Less(gi, si));
                }
            }
        }
        if self.show_addressed || (!query.is_empty() && active.is_empty()) {
            active.extend(addressed);
        }
        active
    }

    fn edit_by_hand(&mut self) -> Notice {
        let (data, item) = self.open_editable()?;
        let copy = read_item_copy_with_lines(data, &item)?;
        let focus = self.finding_cursor.unwrap_or(0);
        self.error = None;
        self.open_is_object = copy.is_object;
        self.mod_pane = Some(code_editor::Content::with_text(&copy.text));
        self.finding_line_for = copy.line_map;
        self.finding_lines = copy.lines;
        self.review = Some(Review::new(
            &copy.text,
            &copy.text,
            t!("Change the right-hand copy, then save it to the merged patch. Rescan to see what's left."),
            None,
        ));
        self.mod_text = Some(copy.text);
        if !self.finding_lines.is_empty() {
            self.focus_finding(focus.min(self.finding_lines.len() - 1));
        }
        None
    }

    fn fix_ai(&mut self, library: &Library) -> Task<Message> {
        let Some((data, item)) = self.open_editable() else {
            return Task::none();
        };
        let Some((category, key)) = item.object.clone() else {
            self.error = Some(t!("This finding is outside a single object. Use Edit by Hand to edit the file directly."));
            return Task::none();
        };
        if self.busy {
            return Task::none();
        }
        let Some(LoadedCopy {
            text: mod_text,
            is_object: true,
            ..
        }) = read_item_copy_with_lines(data, &item)
        else {
            self.error = Some(t!("The mod's copy couldn't be read, so it can't be fixed here."));
            return Task::none();
        };
        let settings = library.settings.clone();
        let position = item.position;
        let file = item.file.clone();
        let findings = item.findings.clone();
        let all = data.findings.clone();
        let docs = data.docs.clone();
        let known = data.known.clone();
        let context = data.context.clone();
        let game_dir = data.game_dir.clone();
        let mod_name = data.names.get(position).cloned().unwrap_or_default();
        let cancel = CancelToken::new();
        let job_cancel = cancel.clone();
        let run = self.ai_thinking.start();
        self.fix_run = run;
        self.busy = true;
        self.error = None;
        self.fixing = self.open;
        self.cancel = Some(cancel);
        self.stopping = false;
        let (tx, rx) = std::sync::mpsc::channel::<ai::Progress>();
        Task::stream(iced::stream::channel(
            32,
            move |mut out: iced::futures::channel::mpsc::Sender<Message>| async move {
                let job = tokio::task::spawn_blocking(move || {
                    let settings = settings.with_keyring().settings;
                    let provider = settings.ready_provider().ok_or_else(|| t!("Set up an AI provider in the settings first"))?;
                    ai::set_instructions(&settings.ai_instructions);
                    let mod_copy = Source {
                        label: mod_name,
                        file: file.clone(),
                        text: mod_text,
                    };
                    let problems = problems_for_model(&findings);
                    let target_names: HashSet<String> = findings.iter().map(|f| f.name.clone()).collect();
                    let check_unsure = findings.iter().any(|f| f.problem == Problem::Unsure);
                    // Names that may come from a mod that isn't installed (excluding names the user explicitly asked to fix here).
                    let leave: HashSet<String> = all
                        .iter()
                        .filter(|f| f.problem == Problem::Elsewhere && !target_names.contains(&f.name))
                        .map(|f| f.name.clone())
                        .collect();
                    // For missing events: each namespace's events that do exist.
                    let namespaces: HashMap<String, Vec<String>> = findings
                        .iter()
                        .filter(|f| f.problem == Problem::NoEvent)
                        .filter_map(|f| Some((f.name.rsplit_once('.')?.0.to_owned(), f.siblings.clone())))
                        .collect();
                    let mut names: Vec<String> = findings.iter().map(|f| f.name.clone()).collect();
                    names.sort();
                    names.dedup();
                    let game = source::vanilla(&game_dir, &category, &key);
                    let names_ref: Vec<&str> = names.iter().map(String::as_str).collect();
                    let reference = docs.reference(&names_ref, 6000);
                    let check = |text: &str| -> Result<String, String> {
                        let script = merge_dialog::validate(&category, &key, text)?;
                        let remaining: Vec<_> = script_check::check_text(&context, &known, &file, &script)
                            .into_iter()
                            .filter(|(_, name, _, problem)| {
                                (*problem != Problem::Unsure || (check_unsure && target_names.contains(name))) && !leave.contains(name)
                            })
                            .collect();
                        let mut events: Vec<String> = script_check::fired_events(&file, &script)
                            .into_iter()
                            .filter(|id| {
                                id.rsplit_once('.')
                                    .and_then(|(namespace, _)| namespaces.get(namespace))
                                    .is_some_and(|ids| !ids.contains(id))
                            })
                            .collect();
                        events.sort();
                        events.dedup();
                        if !events.is_empty() {
                            return Err(format!("it still fires events that don't exist: {}", events.join(", ")));
                        }
                        if remaining.is_empty() {
                            return Ok(script);
                        }
                        let mut words: Vec<String> = remaining.into_iter().map(|(_, name, _, _)| name).collect();
                        words.sort();
                        words.dedup();
                        Err(format!("it still uses names the current game doesn't have: {}", words.join(", ")))
                    };
                    let checked = ai::fix_script_checked_cancellable(
                        &provider,
                        &category,
                        &key,
                        &mod_copy,
                        game.as_ref(),
                        &problems,
                        &reference,
                        &check,
                        Some(&job_cancel),
                        &mut |p| {
                            let _ = tx.send(p);
                        },
                    )?;
                    let problem = checked.script.as_ref().err().cloned();
                    let script = match &checked.script {
                        Ok(script) => script.clone(),
                        Err(_) => checked.merged.script.clone(),
                    };
                    Ok(FixResult {
                        script,
                        notes: checked.merged.notes,
                        problem,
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
                let result = job.await.unwrap_or_else(|_| Err(t!("The fix failed")));
                let _ = out.send(Message::FixDone(run, result)).await;
            },
        ))
    }

    fn save(&mut self, library: &mut Library) -> Notice {
        let (data, item) = self.open_editable()?;
        let file = item.file.clone();
        let position = item.position;
        let Some(review) = &self.review else { return None };
        if review.problem.is_some() && !review.confirmed {
            return Some((t!("This result failed validation. Use It Anyway to save it, or fix it by hand."), true));
        }
        let text = review.content.text();
        let name = data.names.get(position).cloned().unwrap_or_default();
        let id = data.ids.get(position).cloned().unwrap_or_default();
        if self.open_is_object
            && let Some((category, key)) = &item.object
        {
            let script = match merge_dialog::validate(category, key, &text) {
                Ok(script) => script,
                Err(e) => return Some((e, true)),
            };
            let Some(LoadedCopy {
                text: mod_text,
                is_object: true,
                ..
            }) = read_item_copy_with_lines(data, &item)
            else {
                return Some((t!("The mod's copy couldn't be read, so it can't be fixed here."), true));
            };
            let mut prints = Vec::new();
            if let Some(vanilla) = source::vanilla(&data.game_dir, category, key) {
                prints.push(Print::new(VANILLA, "Vanilla", &vanilla.file, &vanilla.text));
            }
            prints.push(Print::new(&id, &name, &file, &mod_text));
            match library.save_merge(category, key, &script, prints) {
                Ok(message) => {
                    self.review = None;
                    self.error = None;
                    self.ai_thinking.clear();
                    Some((message, false))
                }
                Err(e) => Some((e, true)),
            }
        } else {
            let category = file_merge::category(&file);
            if let Err(e) = file_merge::validate(&category, &text) {
                return Some((e, true));
            }
            let Some(root) = data.roots.get(position).and_then(Option::as_ref) else {
                return Some((t!("The mod's copy couldn't be read, so it can't be fixed here."), true));
            };
            let prints = patch::file_prints(&file, Some(&data.game_dir), &[(id, name, root.clone())]);
            match library.save_file_merge(&file, text.as_bytes(), prints) {
                Ok(message) => {
                    self.review = None;
                    self.error = None;
                    self.ai_thinking.clear();
                    Some((message, false))
                }
                Err(e) => Some((e, true)),
            }
        }
    }

    fn save_bom(&mut self, library: &mut Library, position: usize, file: &str) -> Notice {
        let Some(data) = &self.data else { return None };
        let root = data.roots.get(position).and_then(Option::as_ref)?;
        let id = data.ids.get(position).cloned().unwrap_or_default();
        let name = data.names.get(position).cloned().unwrap_or_default();
        match script_check::fix_bom(root, file, &id, &name, Some(&data.game_dir)) {
            Ok(fix) => match library.save_file_merge(file, &fix.contents, fix.prints) {
                Ok(_) => Some((
                    tf!("Saved a copy of {file} without the byte-order mark to the merged patch", file = file),
                    false,
                )),
                Err(e) => Some((e, true)),
            },
            Err(e) => Some((e, true)),
        }
    }

    fn report(&mut self, library: &Library, group: usize) -> Task<Message> {
        let Some(data) = &self.data else { return Task::none() };
        let Some(mod_group) = data.groups.get(group) else { return Task::none() };
        let mod_id = data.ids.get(mod_group.position).map_or("", String::as_str);
        let findings: Vec<Finding> = mod_group
            .reportable()
            .into_iter()
            .filter(|f| !library.settings.ignored.contains(&finding_ignore_key(mod_id, f)))
            .collect();
        if findings.is_empty() {
            return Task::none();
        }
        let name = data.names.get(mod_group.position).cloned().unwrap_or_default();
        let roots = data.roots.clone();
        let version = library.game_version().map(str::to_owned);
        let position = mod_group.position;
        let settings = library.settings.clone();
        let cancel = CancelToken::new();
        let job_cancel = cancel.clone();
        let mut thinking = AiThinking::default();
        let run = thinking.start();
        self.report = Some(ReportSheet {
            name: name.clone(),
            text: String::new(),
            running: true,
            stopping: false,
            error: None,
            cancel: Some(cancel),
            thinking,
        });
        self.report_cancel = self.report.as_ref().and_then(|sheet| sheet.cancel.clone());
        let (tx, rx) = std::sync::mpsc::channel::<ai::Progress>();
        Task::stream(iced::stream::channel(
            32,
            move |mut out: iced::futures::channel::mpsc::Sender<Message>| async move {
                let job = tokio::task::spawn_blocking(move || {
                    let settings = settings.with_keyring().settings;
                    let provider = settings.ready_provider().ok_or_else(|| t!("Set up an AI provider in the settings first"))?;
                    ai::set_instructions(&settings.ai_instructions);
                    let (problems, more) = report_problems(&roots, &findings);
                    let (mod_version, supported_version) = descriptor_versions(&roots, position);
                    let question = ai::ReportQuestion {
                        mod_name: &name,
                        mod_version: mod_version.as_deref(),
                        supported_version: supported_version.as_deref(),
                        game_version: version.as_deref(),
                        manager_version: env!("CARGO_PKG_VERSION"),
                        problems: &problems,
                        more,
                    };
                    ai::report_cancellable(&provider, &question, Some(&job_cancel), &mut |p| {
                        let _ = tx.send(p);
                    })
                    .map(|merged| merged.notes)
                });
                loop {
                    match rx.try_recv() {
                        Ok(progress) => {
                            let _ = out.send(Message::ReportStream(run, progress)).await;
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
                    let _ = out.send(Message::ReportStream(run, progress)).await;
                }
                let result = job.await.unwrap_or_else(|_| Err(t!("The report failed")));
                let _ = out.send(Message::ReportDone(run, result)).await;
            },
        ))
    }

    fn tab_bar<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let on_check = self.tab == Tab::Check;
        let on_impact = self.tab == Tab::Impact;
        container(
            row![
                button(text(t!("Script Check")).size(13))
                    .padding([6, 12])
                    .on_press(Message::SwitchTab(Tab::Check))
                    .style(move |_, s| segment(p, on_check, false, s)),
                button(text(t!("Override Impact")).size(13))
                    .padding([6, 12])
                    .on_press(Message::SwitchTab(Tab::Impact))
                    .style(move |_, s| segment(p, on_impact, false, s)),
            ]
            .spacing(2),
        )
        .padding(3)
        .style(move |_| segment_track(p))
        .into()
    }

    fn impact_kind_label(kind: ImpactKind) -> String {
        match kind {
            ImpactKind::BrokenReference => t!("Broken ref"),
            ImpactKind::DroppedProducer => t!("Dropped producer"),
            ImpactKind::OverriddenDependency => t!("Overridden dep"),
            ImpactKind::MissingReference => t!("Missing ref"),
        }
    }

    fn impact_view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let run_btn = button(
            row![
                icon(icons::REFRESH, 14, p.on_accent),
                text(if self.impact_loading { t!("Scanning…") } else { t!("Run Impact Scan") })
                    .size(13)
                    .color(c(p.on_accent)),
            ]
            .spacing(6)
            .align_y(iced::Center),
        )
        .padding([7, 14])
        .on_press_maybe((!self.impact_loading && self.last_analysis.is_some()).then_some(Message::RunImpact))
        .style(move |_, s| pill(p.accent, p.on_accent, s));

        let head = row![self.tab_bar(p), space().width(Fill), run_btn].spacing(10).align_y(iced::Center);

        let Some(report) = &self.impact_report else {
            let body = if self.impact_loading {
                placeholder(p, t!("Analyzing override impact…"), t!("Checking active scripts, flags, and inline scripts."))
            } else {
                placeholder(
                    p,
                    t!("Override Impact Analyzer"),
                    t!(
                        "Run an on-demand static scan to find broken references, dropped flag/event producers, overridden dependencies, and missing inline scripts or technologies."
                    ),
                )
            };
            return column![head, body].spacing(12).height(Fill).into();
        };

        let ignored_count = report.findings.iter().filter(|f| library.settings.ignored.contains(&f.ignore_key())).count();
        let active_total = report.findings.len().saturating_sub(ignored_count);

        let summary_row = row![
            chip(tnf!("{count} finding", "{count} findings", count = active_total), p.accent),
            chip(
                tf!("Broken: {count}", count = report.counts_by_kind[ImpactKind::BrokenReference.index()]),
                p.error
            ),
            chip(
                tf!("Dropped: {count}", count = report.counts_by_kind[ImpactKind::DroppedProducer.index()]),
                p.warning
            ),
            chip(
                tf!("Overridden: {count}", count = report.counts_by_kind[ImpactKind::OverriddenDependency.index()]),
                p.muted
            ),
            chip(
                tf!("Missing: {count}", count = report.counts_by_kind[ImpactKind::MissingReference.index()]),
                p.error
            ),
            if report.truncated {
                chip(
                    tf!("Showing first {shown} of {total}", shown = report.findings.len(), total = report.total_findings),
                    p.warning,
                )
            } else {
                space().into()
            },
            space().width(Fill),
            button(
                row![
                    icon(icons::HIDE, 14, p.muted),
                    text(if self.impact_show_ignored { t!("Hide ignored") } else { t!("Show ignored") }).size(12)
                ]
                .spacing(6)
                .align_y(iced::Center),
            )
            .padding([6, 10])
            .on_press(Message::ImpactToggleIgnored)
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center);

        let mut filters = row![
            button(text(t!("All")).size(12))
                .padding([5, 10])
                .on_press(Message::ImpactFilter(None))
                .style(move |_, s| filter_chip(p, self.impact_filter.is_none(), s))
        ]
        .spacing(6);
        for kind in [
            ImpactKind::BrokenReference,
            ImpactKind::DroppedProducer,
            ImpactKind::OverriddenDependency,
            ImpactKind::MissingReference,
        ] {
            let active = self.impact_filter == Some(kind);
            filters = filters.push(
                button(text(Self::impact_kind_label(kind)).size(12))
                    .padding([5, 10])
                    .on_press(Message::ImpactFilter(Some(kind)))
                    .style(move |_, s| filter_chip(p, active, s)),
            );
        }

        let mut list = column![].spacing(8);

        if !report.groups.is_empty() && self.impact_filter.is_none() {
            let mut groups_col = column![text(t!("Override groups")).size(14).color(c(p.muted))].spacing(6);
            for g in report.groups.iter().take(25) {
                let gkey = format!("{}:{}:{}", g.conflict_category, g.conflict_key, g.winner_mod);
                let expanded = self.impact_expanded_groups.contains(&gkey);
                let chevron = if expanded { "▾" } else { "▸" };
                let g_header = button(
                    row![
                        text(chevron).size(12).color(c(p.muted)),
                        text(format!("{} / {}", g.conflict_category, g.conflict_key)).size(13).font(MONO),
                        space().width(Fill),
                        if !g.winner_mod.is_empty() {
                            chip(tf!("Winner: {name}", name = g.winner_mod.as_str()), p.accent)
                        } else {
                            space().into()
                        },
                        chip(tnf!("{count} finding", "{count} findings", count = g.finding_count), p.muted),
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                )
                .width(Fill)
                .padding([8, 12])
                .on_press(Message::ImpactToggleGroup(gkey.clone()))
                .style(move |_, s| ghost(p.on_window, s));

                let mut g_card = column![g_header].spacing(4);
                if expanded {
                    let syms = g.symbols.join(", ");
                    let mods = g.overridden_mods.join(", ");
                    g_card = g_card.push(
                        column![
                            text(tf!("Affected mods: {mods}", mods = mods)).size(12).color(c(p.muted)),
                            text(tf!("Symbols: {symbols}", symbols = syms)).size(12).font(MONO).color(c(p.on_window)),
                        ]
                        .spacing(3)
                        .padding([0, 14]),
                    );
                }
                groups_col = groups_col.push(container(g_card).width(Fill).padding(4).style(move |_| surface(p.container, p.on_window, 10.0)));
            }
            list = list.push(groups_col);
        }

        let visible: Vec<&ImpactFinding> = report
            .findings
            .iter()
            .filter(|f| self.impact_filter.is_none_or(|k| f.kind == k))
            .filter(|f| self.impact_show_ignored || !library.settings.ignored.contains(&f.ignore_key()))
            .collect();

        if visible.is_empty() {
            list = list.push(note(p, t!("No impact findings match the current filter."), p.muted));
        } else {
            for f in visible {
                let ikey = f.ignore_key();
                let is_ign = library.settings.ignored.contains(&ikey);
                let expanded = self.impact_expanded_findings.contains(&f.id);
                let tone = match f.severity {
                    ImpactSeverity::Error => p.error,
                    ImpactSeverity::Warning => p.warning,
                    ImpactSeverity::Info => p.muted,
                };
                let can_open_conflict = !f.overridden_by.is_empty()
                    && self.last_analysis.as_ref().is_some_and(|a| {
                        a.report.objects.iter().any(|o| o.category == f.conflict_category && o.key == f.conflict_key)
                            || f.conflict_file.as_deref().is_some_and(|cf| a.report.files.iter().any(|fc| fc.path == cf))
                    });

                let mut header = row![
                    chip(Self::impact_kind_label(f.kind), tone),
                    text(f.summary.clone()).size(13),
                    space().width(Fill),
                    chip(tnf!("{count} ref", "{count} refs", count = f.total_call_sites), p.muted),
                ]
                .spacing(8)
                .align_y(iced::Center);
                if can_open_conflict {
                    header = header.push(
                        button(text(t!("Open Conflict")).size(12))
                            .padding([4, 10])
                            .on_press(Message::ImpactOpenConflict(
                                f.conflict_category.clone(),
                                f.conflict_key.clone(),
                                f.conflict_file.clone(),
                            ))
                            .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    );
                }
                header = header.push(
                    button(text(if is_ign { t!("Unignore") } else { t!("Ignore") }).size(12))
                        .padding([4, 10])
                        .on_press(if is_ign { Message::Unignore(ikey) } else { Message::Ignore(ikey) })
                        .style(move |_, s| ghost(p.on_window, s)),
                );

                let toggle_btn = button(header)
                    .width(Fill)
                    .padding([8, 12])
                    .on_press(Message::ImpactToggleFinding(f.id.clone()))
                    .style(move |_, s| ghost(p.on_window, s));

                let mut item = column![toggle_btn].spacing(4);
                if expanded {
                    let mut sites_col = column![text(f.detail.clone()).size(12).color(c(p.muted))].spacing(4).padding([0, 14]);
                    for site in &f.call_sites {
                        sites_col = sites_col.push(
                            text(format!("{} — {}:{}  {}", site.mod_name, site.file, site.line, site.snippet))
                                .size(11)
                                .font(MONO)
                                .color(c(p.on_window)),
                        );
                    }
                    item = item.push(sites_col);
                }
                list = list.push(container(item).width(Fill).padding(4).style(move |_| surface(p.container, p.on_window, 10.0)));
            }
        }

        column![head, summary_row, filters, scrollable(list).width(Fill).height(Fill),]
            .spacing(10)
            .height(Fill)
            .into()
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        if self.tab == Tab::Impact {
            return self.impact_view(library, p);
        }
        let Some(data) = &self.data else {
            let title = if self.loading {
                t!("Checking your mods' scripts…")
            } else {
                t!("Script Check")
            };
            let about = self
                .error
                .clone()
                .unwrap_or_else(|| t!("Scan the load order to check the effects, triggers and events your mods use."));
            return column![self.tab_bar(p), placeholder(p, title, about)].spacing(12).height(Fill).into();
        };
        let intro = {
            let mut intro = t!(
                "These scripts use effects, triggers or scopes this version of Stellaris doesn't have, or fire events nothing defines. The game skips them without saying so, so the features they belong to quietly stop working."
            );
            if data.docs_outdated {
                intro.push_str("\n\n");
                intro.push_str(&t!(
                    "The game's script documentation is from before its last update. Start Stellaris once to refresh it, then rescan."
                ));
            }
            intro
        };
        let ignored = library.settings.ignored.iter().filter(|key| key.starts_with(IGNORE_PREFIX)).count();
        let addressed_toggle = button(
            row![
                icon(icons::OK, 14, p.success),
                text(if self.show_addressed { t!("Hide addressed") } else { t!("Show addressed") }).size(12)
            ]
            .spacing(6)
            .align_y(iced::Center),
        )
        .padding([6, 10])
        .on_press(Message::ToggleAddressed)
        .style(move |_, s| pill(p.container_high, p.on_window, s));
        let head = row![
            self.tab_bar(p),
            text(t!("Script Problems")).size(20),
            if ignored > 0 {
                chip(tnf!("{count} ignored", "{count} ignored", count = ignored), p.muted)
            } else {
                space().into()
            },
            addressed_toggle,
            space().width(Fill),
            text(tnf!(
                "{count} problem in {mods}",
                "{count} problems in {mods}",
                count = data.findings.len(),
                mods = tnf!("{count} mod", "{count} mods", count = data.groups.len())
            ))
            .size(12)
            .color(c(p.muted)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        let body = row![self.list(library, p, data), self.detail(library, p, data)].spacing(12).height(Fill);
        column![head, banner(p, intro, p.accent), body].spacing(12).into()
    }

    fn list<'a>(&'a self, library: &'a Library, p: &'a Palette, data: &'a Data) -> Element<'a, Message> {
        let query = self.search.trim().to_lowercase();
        let matches = |haystack: &str| query.is_empty() || haystack.to_lowercase().contains(&query);
        // One button hides a finding or a whole mod; when ignored findings
        // are shown the same button brings them back.
        let ignore_button = |label: String, key: String, ignored: bool| -> Element<'a, Message> {
            let glyph = if ignored { icons::OK } else { icons::HIDE };
            button(row![icon(glyph, 12, p.muted), text(label).size(11)].spacing(4).align_y(iced::Center))
                .padding([4, 8])
                .on_press(if ignored { Message::Unignore(key) } else { Message::Ignore(key) })
                .style(move |_, s| ghost(p.muted, s))
                .into()
        };
        let status_mark = |ignored: bool, fixed: bool| -> Element<'a, Message> {
            if fixed {
                chip(t!("Fixed"), p.success)
            } else if ignored {
                chip(t!("Ignored"), p.muted)
            } else {
                space().into()
            }
        };
        let mut active_cards: Vec<Element<'a, Message>> = Vec::new();
        let mut addressed_cards: Vec<Element<'a, Message>> = Vec::new();
        let mut addressed_count = 0usize;
        for (gi, group) in data.groups.iter().enumerate() {
            if group.empty() {
                continue;
            }
            let mod_name = data.names.get(group.position).cloned().unwrap_or_default();
            let mod_id = data.ids.get(group.position).map_or("", String::as_str);
            let this_mod = mod_ignore_key(mod_id);
            let mod_ignored = is_ignored(library, &this_mod);
            let mod_matches = matches(&mod_name);
            if !mod_matches
                && !group.objects.iter().any(|o| matches(&o.key) || matches(&o.category) || matches(&o.file))
                && !group.boms.iter().any(|f| matches(&f.file))
                && !group.loose.iter().any(|f| matches(&f.file) || matches(&f.name))
                && !group.dead.iter().any(|o| matches(&o.key) || matches(&o.category) || matches(&o.file))
                && !group.elsewhere.iter().any(|f| matches(&f.file) || matches(&f.name))
                && !group.less.iter().any(|f| matches(&f.file) || matches(&f.name))
            {
                continue;
            }
            let reportable = group.reportable();
            let make_report_btn = || -> Element<'a, Message> {
                if reportable.is_empty() {
                    space().into()
                } else {
                    button(
                        row![icon(icons::AI, 15, p.on_window), text(t!("Write Bug Report")).size(12)]
                            .spacing(6)
                            .align_y(iced::Center),
                    )
                    .padding([6, 10])
                    .on_press(Message::Report(gi))
                    .style(move |_, s| pill(p.container_high, p.on_window, s))
                    .into()
                }
            };
            let toggle = |label: String, open: bool, message: Message| -> Element<'a, Message> {
                let glyph = if open { icons::DOWN_ARROW } else { icons::NEXT };
                button(
                    row![icon(glyph, 12, p.muted), text(label).size(11).color(c(p.muted)), space().width(Fill)]
                        .spacing(6)
                        .align_y(iced::Center),
                )
                .width(Fill)
                .padding([4, 6])
                .on_press(message)
                .style(move |_, s| ghost(p.on_window, s))
                .into()
            };

            let mut active_rows = column![].spacing(2);
            let mut active_items = 0usize;
            let mut addressed_rows = column![].spacing(2);
            let mut group_addressed_items = 0usize;

            let object_row = |target: Target, object: &'a ObjectGroup, key: String, ignored: bool, fixed: bool, compact: bool| -> Element<'a, Message> {
                let open = self.open == Some(target);
                let problems = tnf!("{count} problem", "{count} problems", count = object.findings.len());
                let open_button = if compact {
                    button(
                        row![
                            text(tf!("{key} · {problems}", key = object.key.as_str(), problems = problems))
                                .font(MONO)
                                .size(11)
                                .color(if open { c(p.on_window) } else { c(p.muted) })
                                .width(Fill),
                            status_mark(ignored, fixed),
                            icon(icons::NEXT, 12, p.muted),
                        ]
                        .spacing(6)
                        .align_y(iced::Center),
                    )
                    .width(Fill)
                    .padding([5, 8])
                    .on_press(Message::Open(target))
                    .style(move |_, s| if open { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
                } else {
                    let subtitle = tf!("{category} · {problems}", category = object.category.as_str(), problems = problems);
                    button(
                        row![
                            column![text(object.key.as_str()).font(MONO).size(13), text(subtitle).size(11).color(c(p.muted))]
                                .spacing(3)
                                .width(Fill),
                            status_mark(ignored, fixed),
                            icon(icons::NEXT, 14, p.muted),
                        ]
                        .spacing(8)
                        .align_y(iced::Center),
                    )
                    .width(Fill)
                    .padding([8, 10])
                    .on_press(Message::Open(target))
                    .style(move |_, s| if open { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
                };
                row![open_button, ignore_button(if ignored { t!("Show again") } else { t!("Ignore") }, key, ignored)]
                    .spacing(4)
                    .align_y(iced::Center)
                    .into()
            };

            let finding_row = |target: Target, f: &'a Finding, key: String, ignored: bool, fixed: bool, show_desc: bool| -> Element<'a, Message> {
                let open = self.open == Some(target);
                let label: Element<'a, Message> = if show_desc {
                    column![
                        text(format!("{}:{}", f.file, f.line)).font(MONO).size(11),
                        text(describe(f)).size(11).color(c(p.muted)),
                    ]
                    .spacing(2)
                    .width(Fill)
                    .into()
                } else {
                    text(format!("{}:{} · {}", f.file, f.line, f.name))
                        .font(MONO)
                        .size(11)
                        .color(if open { c(p.on_window) } else { c(p.muted) })
                        .width(Fill)
                        .into()
                };
                let open_button = button(
                    row![label, status_mark(ignored, fixed), icon(icons::NEXT, 12, p.muted)]
                        .spacing(6)
                        .align_y(iced::Center),
                )
                .width(Fill)
                .padding([5, 8])
                .on_press(Message::Open(target))
                .style(move |_, s| if open { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) });
                row![open_button, ignore_button(if ignored { t!("Show again") } else { t!("Ignore") }, key, ignored)]
                    .spacing(4)
                    .align_y(iced::Center)
                    .into()
            };

            for (oi, object) in group.objects.iter().enumerate() {
                if !(mod_matches || matches(&object.key) || matches(&object.category) || matches(&object.file)) {
                    continue;
                }
                let key = object_ignore_key(mod_id, &object.category, &object.key);
                let ignored = is_ignored(library, &key);
                let fixed = object_is_fixed(library, object);
                let row = object_row(Target::Object(gi, oi), object, key, ignored, fixed, false);
                if mod_ignored || ignored || fixed {
                    addressed_rows = addressed_rows.push(row);
                    group_addressed_items += 1;
                } else {
                    active_rows = active_rows.push(row);
                    active_items += 1;
                }
            }
            for f in &group.boms {
                if !(mod_matches || matches(&f.file)) {
                    continue;
                }
                let key = finding_ignore_key(mod_id, f);
                let ignored = is_ignored(library, &key);
                let fixed = library.merged_file(&f.file);
                let save: Element<'a, Message> = if mod_ignored || ignored || fixed {
                    status_mark(ignored || mod_ignored, fixed)
                } else {
                    button(text(t!("Save Fixed Copy")).size(12))
                        .padding([6, 12])
                        .on_press(Message::SaveBom(f.mod_position, f.file.clone()))
                        .style(move |_, s| pill(p.container_high, p.on_window, s))
                        .into()
                };
                let row = row![
                    column![text(f.file.as_str()).font(MONO).size(12), text(describe(f)).size(11).color(c(p.muted))]
                        .spacing(3)
                        .width(Fill),
                    save,
                    ignore_button(if ignored { t!("Show again") } else { t!("Ignore") }, key, ignored),
                ]
                .spacing(8)
                .align_y(iced::Center);
                if mod_ignored || ignored || fixed {
                    addressed_rows = addressed_rows.push(row);
                    group_addressed_items += 1;
                } else {
                    active_rows = active_rows.push(row);
                    active_items += 1;
                }
            }
            for (li, f) in group.loose.iter().enumerate() {
                if !(mod_matches || matches(&f.file) || matches(&f.name)) {
                    continue;
                }
                let key = finding_ignore_key(mod_id, f);
                let ignored = is_ignored(library, &key);
                let fixed = finding_is_fixed(library, f);
                let row = finding_row(Target::Loose(gi, li), f, key, ignored, fixed, true);
                if mod_ignored || ignored || fixed {
                    addressed_rows = addressed_rows.push(row);
                    group_addressed_items += 1;
                } else {
                    active_rows = active_rows.push(row);
                    active_items += 1;
                }
            }

            let mut active_dead = Vec::new();
            for (di, object) in group.dead.iter().enumerate() {
                if !(mod_matches || matches(&object.key) || matches(&object.category) || matches(&object.file)) {
                    continue;
                }
                let key = object_ignore_key(mod_id, &object.category, &object.key);
                let ignored = is_ignored(library, &key);
                let fixed = object_is_fixed(library, object);
                if mod_ignored || ignored || fixed {
                    addressed_rows = addressed_rows.push(object_row(Target::Dead(gi, di), object, key, ignored, fixed, true));
                    group_addressed_items += 1;
                } else {
                    active_dead.push((di, object, key));
                }
            }
            if !active_dead.is_empty() {
                active_items += active_dead.len();
                active_rows = active_rows.push(toggle(
                    tf!("Not used · {count}", count = active_dead.len()),
                    self.show_dead,
                    Message::ToggleDead,
                ));
                if self.show_dead {
                    for (di, object, key) in active_dead {
                        active_rows = active_rows.push(object_row(Target::Dead(gi, di), object, key, false, false, true));
                    }
                }
            }

            let mut active_elsewhere = Vec::new();
            for (ei, f) in group.elsewhere.iter().enumerate() {
                if !(mod_matches || matches(&f.file) || matches(&f.name)) {
                    continue;
                }
                let key = finding_ignore_key(mod_id, f);
                let ignored = is_ignored(library, &key);
                let fixed = finding_is_fixed(library, f);
                if mod_ignored || ignored || fixed {
                    addressed_rows = addressed_rows.push(finding_row(Target::Elsewhere(gi, ei), f, key, ignored, fixed, false));
                    group_addressed_items += 1;
                } else {
                    active_elsewhere.push((ei, f, key));
                }
            }
            if !active_elsewhere.is_empty() {
                active_items += active_elsewhere.len();
                active_rows = active_rows.push(toggle(
                    tf!("Probably from another mod · {count}", count = active_elsewhere.len()),
                    self.show_elsewhere,
                    Message::ToggleElsewhere,
                ));
                if self.show_elsewhere {
                    for (ei, f, key) in active_elsewhere {
                        active_rows = active_rows.push(finding_row(Target::Elsewhere(gi, ei), f, key, false, false, false));
                    }
                }
            }

            let mut active_less = Vec::new();
            for (si, f) in group.less.iter().enumerate() {
                if !(mod_matches || matches(&f.file) || matches(&f.name)) {
                    continue;
                }
                let key = finding_ignore_key(mod_id, f);
                let ignored = is_ignored(library, &key);
                let fixed = finding_is_fixed(library, f);
                if mod_ignored || ignored || fixed {
                    addressed_rows = addressed_rows.push(finding_row(Target::Less(gi, si), f, key, ignored, fixed, false));
                    group_addressed_items += 1;
                } else {
                    active_less.push((si, f, key));
                }
            }
            if !active_less.is_empty() {
                active_items += active_less.len();
                active_rows = active_rows.push(toggle(
                    tf!("Less certain · {count}", count = active_less.len()),
                    self.show_less,
                    Message::ToggleLess,
                ));
                if self.show_less {
                    for (si, f, key) in active_less {
                        active_rows = active_rows.push(finding_row(Target::Less(gi, si), f, key, false, false, false));
                    }
                }
            }

            if active_items > 0 {
                let header: Element<'a, Message> = row![
                    text(mod_name.clone()).size(15).width(Fill),
                    ignore_button(t!("Ignore this mod"), this_mod.clone(), false),
                    make_report_btn(),
                ]
                .spacing(8)
                .align_y(iced::Center)
                .into();
                active_cards.push(
                    container(column![header, active_rows].spacing(4))
                        .padding(10)
                        .style(move |_| crate::style::card(p))
                        .into(),
                );
            }
            if mod_ignored || group_addressed_items > 0 {
                addressed_count += group_addressed_items.max(usize::from(mod_ignored));
                let header: Element<'a, Message> = row![
                    text(mod_name).size(14).color(c(p.muted)).width(Fill),
                    if mod_ignored { chip(t!("Ignored"), p.muted) } else { space().into() },
                    if mod_ignored {
                        ignore_button(t!("Stop ignoring this mod"), this_mod, true)
                    } else {
                        space().into()
                    },
                ]
                .spacing(8)
                .align_y(iced::Center)
                .into();
                addressed_cards.push(
                    container(column![header, addressed_rows].spacing(4))
                        .padding(10)
                        .style(move |_| crate::style::card(p))
                        .into(),
                );
            }
        }

        let mut list = column![].spacing(12);
        let active_empty = active_cards.is_empty();
        for card in active_cards {
            list = list.push(card);
        }
        if data.groups.iter().all(|g| g.empty()) {
            list = list.push(text(t!("Nothing found: the scripts use only names this game has.")).size(13).color(c(p.muted)));
        } else if active_empty && addressed_count > 0 && query.is_empty() {
            list = list.push(text(t!("All script problems have been addressed.")).size(13).color(c(p.muted)));
        }
        if addressed_count > 0 {
            let expanded = self.show_addressed || (!query.is_empty() && active_empty);
            let glyph = if expanded { icons::DOWN_ARROW } else { icons::NEXT };
            let header = button(
                row![
                    icon(glyph, 14, p.muted),
                    icon(icons::OK, 13, p.success),
                    text(tf!("Addressed · {count}", count = addressed_count)).size(13).color(c(p.muted)),
                    space().width(Fill),
                ]
                .spacing(8)
                .align_y(iced::Center),
            )
            .width(Fill)
            .padding([8, 10])
            .on_press(Message::ToggleAddressed)
            .style(move |_, s| ghost(p.on_window, s));
            list = list.push(header);
            if expanded {
                for card in addressed_cards {
                    list = list.push(card);
                }
            }
        }
        container(
            column![
                text_input(&t!("Search mods, objects and files"), &self.search)
                    .on_input(Message::Search)
                    .padding([8, 12])
                    .style(move |_, s| crate::style::input_field(p, s)),
                scrollable(list).height(Fill),
            ]
            .spacing(10),
        )
        .width(420)
        .height(Fill)
        .padding(14)
        .style(move |_| crate::style::panel(p))
        .into()
    }

    fn detail<'a>(&'a self, library: &'a Library, p: &'a Palette, data: &'a Data) -> Element<'a, Message> {
        let visible = self.visible_targets(library);
        let obj_pos = self.open.and_then(|open| visible.iter().position(|&item| item == open));
        let can_step_obj = visible.len() > 1;
        let obj_nav = row![
            button(
                row![icon(icons::PREVIOUS, 14, p.on_window), text(t!("Prev")).size(12)]
                    .spacing(4)
                    .align_y(iced::Center)
            )
            .padding([5, 10])
            .on_press_maybe(can_step_obj.then_some(Message::StepObject(-1)))
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
            if let Some(pos) = obj_pos {
                Element::from(text(format!("{}/{}", pos + 1, visible.len())).size(12).color(c(p.muted)))
            } else {
                space().into()
            },
            button(
                row![text(t!("Next")).size(12), icon(icons::NEXT, 14, p.on_window)]
                    .spacing(4)
                    .align_y(iced::Center)
            )
            .padding([5, 10])
            .on_press_maybe(can_step_obj.then_some(Message::StepObject(1)))
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
        ]
        .spacing(6)
        .align_y(iced::Center);

        let Some((_data, item)) = self.open_editable() else {
            return placeholder(
                p,
                t!("Pick an object on the left"),
                t!("Each row lists the problems in one object or file. Fixing one saves your corrected copy to the merged patch."),
            );
        };
        let mod_name = data.names.get(item.position).cloned().unwrap_or_default();
        let fixed = match &item.object {
            Some((cat, key)) if self.open_is_object => library.merged(cat, key) || library.merged_file(&item.file),
            _ => library.merged_file(&item.file),
        };
        let ignored = is_ignored(library, &item.ignore_key);
        let can_fix_ai = self.open_is_object && item.object.is_some();
        let head = row![
            column![
                text(item.subtitle.clone()).size(12).color(c(p.accent)),
                text(item.title.clone()).font(MONO).size(22)
            ]
            .spacing(2)
            .width(Fill),
            chip(mod_name.clone(), p.accent),
            if fixed {
                filled_chip(t!("Fixed in the merged patch"), p.success, p.on_success)
            } else {
                space().into()
            },
            obj_nav,
            button(text(t!("Back")).size(12))
                .padding([6, 12])
                .on_press(Message::Close)
                .style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center)
        .padding([0, 4]);
        let active_line = self.finding_cursor.and_then(|idx| self.finding_lines.get(idx).copied());
        let described_items = column(item.findings.iter().enumerate().map(|(idx, f)| {
            let mapped_line = self.finding_line_for.get(idx).copied().flatten();
            let is_active = mapped_line.is_some() && mapped_line == active_line;
            let label = text(describe(f)).size(12).color(if is_active { c(p.on_window) } else { c(p.muted) });
            if let Some(line) = mapped_line {
                button(
                    row![icon(icons::WARNING, 12, if is_active { p.error } else { p.warning }), label]
                        .spacing(6)
                        .align_y(iced::Center),
                )
                .width(Fill)
                .padding([4, 8])
                .on_press(Message::JumpFinding(line))
                .style(move |_, s| {
                    if is_active {
                        pill(p.secondary, p.on_window, s)
                    } else {
                        ghost(p.on_window, s)
                    }
                })
                .into()
            } else {
                container(label).padding([2, 8]).into()
            }
        }))
        .spacing(2);
        let described: Element<'a, Message> = if item.findings.len() > 4 {
            container(scrollable(described_items)).max_height(128).width(Fill).into()
        } else {
            described_items.into()
        };
        let Some(mod_pane) = &self.mod_pane else {
            return column![head, note(p, t!("The mod's copy couldn't be read, so it can't be fixed here."), p.warning)]
                .spacing(12)
                .width(Fill)
                .into();
        };
        let issue_total = self.finding_lines.len();
        let issue_nav = |compact: bool| -> Element<'a, Message> {
            let issue_count = match (issue_total, self.finding_cursor) {
                (0, _) => t!("No issue lines located"),
                (total, Some(at)) => tf!("Issue {number} of {total}", number = at + 1, total = total),
                (total, None) => tnf!("{count} issue", "{count} issues", count = total),
            };
            let prev_content: Element<'a, Message> = if compact {
                icon(icons::UP, 14, p.on_window)
            } else {
                row![icon(icons::UP, 14, p.on_window), text(t!("Prev issue")).size(12)]
                    .spacing(4)
                    .align_y(iced::Center)
                    .into()
            };
            let next_content: Element<'a, Message> = if compact {
                icon(icons::DOWN_ARROW, 14, p.on_window)
            } else {
                row![icon(icons::DOWN_ARROW, 14, p.on_window), text(t!("Next issue")).size(12)]
                    .spacing(4)
                    .align_y(iced::Center)
                    .into()
            };
            let mut bar = row![
                button(prev_content)
                    .padding([4, 8])
                    .on_press_maybe((issue_total > 0).then_some(Message::StepFinding(-1)))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                button(next_content)
                    .padding([4, 8])
                    .on_press_maybe((issue_total > 0).then_some(Message::StepFinding(1)))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                text(issue_count).size(12).color(c(p.muted)),
            ]
            .spacing(6)
            .align_y(iced::Center);
            if let Some(line) = active_line {
                bar = bar.push(text(tf!("Line {line}", line = line + 1)).font(MONO).size(11).color(c(p.muted)));
            }
            bar.into()
        };
        let body: Element<'a, Message> = match &self.review {
            Some(review) => {
                let total = review.diff.hunks.len();
                let count = match (total, review.change) {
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
                    .on_press_maybe(review.change.map(|_| Message::TakeChange))
                    .style(move |_, s| pill(p.container_high, p.on_window, s));
                let mut change_bar = row![nav(icons::UP, -1), nav(icons::DOWN_ARROW, 1), text(count).size(12).color(c(p.muted)), take]
                    .spacing(6)
                    .align_y(iced::Center)
                    .padding([0, 4]);
                if issue_total > 0 {
                    change_bar = change_bar.push(space().width(Fill)).push(issue_nav(true));
                }

                let left_lines = mod_pane.line_count();
                let left = script_pane(
                    p,
                    mod_name.clone(),
                    item.file.clone(),
                    mod_pane,
                    tool_ui::diff_line_backgrounds(&review.diff, left_lines, true, review.change, p),
                    tool_ui::diff_gutter_bars(&review.diff, left_lines, true, review.change, p),
                    tool_ui::diff_inline_actions(&review.diff, left_lines, p),
                    true,
                    Message::ModPaneAction,
                );
                let right_lines = review.content.line_count();
                let right = script_pane(
                    p,
                    t!("Fixed copy"),
                    item.file.clone(),
                    &review.content,
                    tool_ui::diff_line_backgrounds(&review.diff, right_lines, false, review.change, p),
                    tool_ui::diff_gutter_bars(&review.diff, right_lines, false, review.change, p),
                    Vec::new(),
                    false,
                    Message::EditorAction,
                );
                let panes = row![
                    container(left).width(iced::Length::FillPortion(1)),
                    container(right).width(iced::Length::FillPortion(1))
                ]
                .spacing(12)
                .height(Fill);
                column![change_bar, panes].spacing(8).height(Fill).into()
            }
            None => {
                let line_count = mod_pane.line_count();
                let mut backgrounds = vec![None; line_count];
                let mut bars = vec![None; line_count];
                for &line in &self.finding_lines {
                    if line < line_count {
                        let is_active = Some(line) == active_line;
                        backgrounds[line] = Some(if is_active { alpha(p.error, 0.24) } else { alpha(p.warning, 0.16) });
                        bars[line] = Some(if is_active { c(p.error) } else { c(p.warning) });
                    }
                }
                let pane = script_pane(
                    p,
                    mod_name.clone(),
                    item.file.clone(),
                    mod_pane,
                    backgrounds,
                    bars,
                    Vec::new(),
                    false,
                    Message::ModPaneAction,
                );
                if issue_total > 0 {
                    column![container(issue_nav(false)).padding([0, 4]), pane].spacing(8).height(Fill).into()
                } else {
                    pane
                }
            }
        };
        let mut notes = column![].spacing(6);
        if let Some(extra) = item.context_note {
            notes = notes.push(note(p, extra, p.muted));
        }
        if let Some(review) = &self.review
            && !review.notes.trim().is_empty()
        {
            notes = notes.push(note(p, review.notes.trim().to_owned(), p.success));
        }
        let rejected = self.review.as_ref().and_then(|review| review.problem.clone());
        if let Some(problem) = &rejected {
            let message = if self.review.as_ref().is_some_and(|r| r.confirmed) {
                tf!(
                    "The model's result failed validation: {problem}. You chose to use it anyway: check it before saving.",
                    problem = problem.as_str()
                )
            } else {
                tf!(
                    "The model's result failed validation: {problem}. It is shown as a draft only. Fix it by hand, use it anyway, or discard it and try again.",
                    problem = problem.as_str()
                )
            };
            notes = notes.push(note(p, message, p.error));
        }
        if let Some(error) = &self.error {
            notes = notes.push(note(p, error.clone(), p.error));
        }
        let actions: Element<'a, Message> = match &self.review {
            Some(review) => {
                let mut buttons = row![
                    button(text(t!("Discard")).size(13))
                        .padding([10, 16])
                        .on_press(Message::Discard)
                        .style(move |_, s| ghost(p.on_window, s)),
                    space().width(Fill),
                ];
                if rejected.is_some() && !review.confirmed {
                    buttons = buttons.push(
                        button(text(t!("Use It Anyway")).size(13))
                            .padding([10, 16])
                            .on_press(Message::UseAnyway)
                            .style(move |_, s| pill(p.warning, p.on_warning, s)),
                    );
                }
                buttons = buttons.push(
                    button(text(t!("Save to Merged Patch")).size(13))
                        .padding([10, 18])
                        .on_press(Message::Save)
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                );
                buttons.spacing(8).align_y(iced::Center).into()
            }
            None => {
                let mut row_btns = row![];
                if can_fix_ai {
                    row_btns = row_btns.push(
                        button(
                            row![
                                icon(icons::AI, 18, p.on_accent),
                                text(if self.busy {
                                    if self.stopping { t!("Stopping…") } else { t!("Fixing…") }
                                } else {
                                    t!("Fix with AI")
                                })
                                .size(14)
                                .color(c(p.on_accent))
                            ]
                            .spacing(8)
                            .align_y(iced::Center),
                        )
                        .padding([10, 18])
                        .on_press_maybe((!self.busy).then_some(Message::FixAi))
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    );
                }
                row_btns = row_btns
                    .push(
                        button(text(t!("Edit by Hand")).size(13))
                            .padding([10, 16])
                            .on_press_maybe((!self.busy).then_some(Message::Edit))
                            .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    )
                    .push(
                        button(text(t!("Stop")).size(13))
                            .padding([10, 16])
                            .on_press_maybe(self.busy.then_some(Message::StopFix))
                            .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    )
                    .push(space().width(Fill))
                    .push(
                        button(
                            row![
                                icon(if ignored { icons::OK } else { icons::HIDE }, 14, p.on_window),
                                text(if ignored { t!("Show again") } else { t!("Ignore") }).size(13),
                            ]
                            .spacing(6)
                            .align_y(iced::Center),
                        )
                        .padding([10, 14])
                        .on_press(if ignored {
                            Message::Unignore(item.ignore_key)
                        } else {
                            Message::Ignore(item.ignore_key)
                        })
                        .style(move |_, s| ghost(p.on_window, s)),
                    );
                row_btns.spacing(8).align_y(iced::Center).into()
            }
        };
        let actions = container(actions).padding(12).width(Fill).style(move |_| crate::style::panel(p));
        let mut page = column![head, described, body, notes].spacing(12).width(Fill);
        if let Some(thinking) = tool_ui::reasoning_pane(
            p,
            &self.ai_thinking,
            self.busy && self.fixing == self.open,
            self.stopping,
            thinking_id(),
            t!("AI fix finished"),
            Message::ToggleThinking,
            Some(Message::StopFix),
            Message::ThinkingScrolled,
        ) {
            page = page.push(thinking);
        }
        page.push(actions).into()
    }

    /// The bug report, while the AI writes it and once it has.
    pub fn overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.report.as_ref()?;
        let body: Element<'a, Message> = if let Some(error) = &sheet.error {
            container(note(p, error.clone(), p.error)).height(Fill).into()
        } else if sheet.running && sheet.text.is_empty() {
            container(note(p, t!("The AI is writing the report…"), p.accent)).height(Fill).into()
        } else if sheet.text.is_empty() {
            space().height(Fill).into()
        } else {
            container(scrollable(text(sheet.text.as_str()).size(12.5).font(MONO).wrapping(text::Wrapping::Word)).height(Fill))
                .padding(12)
                .width(Fill)
                .height(Fill)
                .style(move |_| surface(p.window, p.on_window, 20.0))
                .into()
        };
        let mut content = column![
            text(tf!("Bug Report for {name}", name = sheet.name.as_str())).size(20),
            text(t!("The AI writes a report you can copy and send to the mod's author. Check it before posting."))
                .size(13)
                .color(c(p.muted)),
            body,
        ]
        .spacing(12);
        if let Some(thinking) = tool_ui::reasoning_pane(
            p,
            &sheet.thinking,
            sheet.running,
            sheet.stopping,
            report_thinking_id(),
            t!("AI report finished"),
            Message::ToggleReportThinking,
            Some(Message::StopReport),
            Message::ReportThinkingScrolled,
        ) {
            content = content.push(thinking);
        }
        content = content.push(
            row![
                space().width(Fill),
                button(text(if sheet.stopping { t!("Stopping…") } else { t!("Stop") }).size(14))
                    .padding([10, 18])
                    .on_press_maybe((sheet.running && !sheet.stopping).then_some(Message::StopReport))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                button(text(t!("Close")).size(14))
                    .padding([10, 18])
                    .on_press(Message::CloseReport)
                    .style(move |_, s| ghost(p.on_window, s)),
                button(text(t!("Copy Report")).size(14))
                    .padding([10, 18])
                    .on_press_maybe((!sheet.running && !sheet.text.trim().is_empty()).then_some(Message::CopyReport))
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
            ]
            .spacing(8),
        );
        let card = container(content)
            .padding(22)
            .width(820)
            .height(620)
            .style(move |_| surface(p.container_high, p.on_window, 28.0));
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
            ..Default::default()
        }))
        .on_press(Message::CloseReport);
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }
}

fn thinking_id() -> iced::widget::Id {
    iced::widget::Id::new("script-check-thinking")
}

fn report_thinking_id() -> iced::widget::Id {
    iced::widget::Id::new("script-check-report-thinking")
}

#[allow(clippy::too_many_arguments)]
fn script_pane<'a>(
    p: &'a Palette,
    title: String,
    subtitle: String,
    content: &'a code_editor::Content,
    backgrounds: Vec<Option<Color>>,
    bars: Vec<Option<Color>>,
    inline_actions: Vec<Option<code_editor::InlineAction>>,
    allow_inline: bool,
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
        .line_backgrounds(backgrounds);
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

fn follow(rows: &[diff::Row], from_left: bool, source: &code_editor::Content, target: &mut code_editor::Content) {
    let Some(top) = source.scroll_top() else { return };
    if let Some(line) = counterpart(rows, from_left, clamp_top(top, source.line_count())) {
        target.scroll_to_line(line);
    }
}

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

/// Reads the game's documentation and checks every enabled mod against it.
/// `Err` explains why the check can't run.
fn build(analysis: &Analysis, user_dir: &Path, game: Option<&drukhal_core::paradox::game::GameInstall>, patch: &Path) -> Result<Data, String> {
    let Some(game) = game else {
        return Err(t!(
            "Stellaris wasn't found, so its script documentation can't be read. Set where it is in Preferences."
        ));
    };
    let Some(docs) = script_docs::load(user_dir) else {
        return Err(t!("Stellaris writes its script documentation when it starts. Start it once, then rescan."));
    };
    let game_dir = game.dir.clone();
    let version = game.version.clone().unwrap_or_default();
    let context = script_check::ensure_context(&base_game::dir().join("script-context"), &game_dir, &docs, &version);
    let mut folders: Vec<&Path> = vec![game_dir.as_path()];
    folders.extend(analysis.roots.iter().flatten().map(PathBuf::as_path));
    let known = script_check::known(&docs, &folders);
    script_check::load_scripted_params(&folders);
    let log = std::fs::read(error_log::path(user_dir))
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let findings = script_check::check_mods(&context, &known, &analysis.roots, &analysis.report, Some(patch), &error_log::bom_files(&log));
    let groups = group(&findings);
    Ok(Data {
        revision: analysis.revision,
        names: analysis.names.clone(),
        ids: analysis.ids.clone(),
        roots: analysis.roots.clone(),
        game_dir: game_dir.clone(),
        docs_outdated: script_docs::older_than(user_dir, &game.exe),
        findings,
        groups,
        context: Arc::new(context),
        known: Arc::new(known),
        docs: Arc::new(docs),
    })
}

/// Sorts findings into one group per mod, as the GTK app did: objects to fix,
/// then files, then what may or may not matter.
fn group(findings: &[Finding]) -> Vec<ModGroup> {
    let mut objects: BTreeMap<(usize, String, String, String), ObjectGroup> = BTreeMap::new();
    let mut loose: BTreeMap<usize, Vec<Finding>> = BTreeMap::new();
    let mut boms: BTreeMap<usize, Vec<Finding>> = BTreeMap::new();
    let mut less: BTreeMap<usize, Vec<Finding>> = BTreeMap::new();
    let mut elsewhere: BTreeMap<usize, Vec<Finding>> = BTreeMap::new();
    for finding in findings {
        match &finding.object {
            Some((category, key)) => {
                let id = (finding.mod_position, category.clone(), key.clone(), finding.file.clone());
                objects
                    .entry(id)
                    .or_insert_with(|| ObjectGroup {
                        position: finding.mod_position,
                        category: category.clone(),
                        key: key.clone(),
                        file: finding.file.clone(),
                        findings: Vec::new(),
                        unused: false,
                    })
                    .findings
                    .push(finding.clone());
            }
            None if finding.problem == Problem::Bom => boms.entry(finding.mod_position).or_default().push(finding.clone()),
            None if finding.problem == Problem::Unsure => less.entry(finding.mod_position).or_default().push(finding.clone()),
            None if finding.problem == Problem::Elsewhere => elsewhere.entry(finding.mod_position).or_default().push(finding.clone()),
            None => loose.entry(finding.mod_position).or_default().push(finding.clone()),
        }
    }
    // Objects with only uncertain findings have nothing to fix.
    let mut certain: Vec<ObjectGroup> = Vec::new();
    for (_, mut object) in objects {
        let fixable = object.findings.iter().any(|f| !matches!(f.problem, Problem::Unsure | Problem::Elsewhere));
        if fixable {
            object.unused = object.findings.iter().all(|f| f.unused);
            certain.push(object);
        } else {
            for finding in object.findings {
                let list = if finding.problem == Problem::Elsewhere { &mut elsewhere } else { &mut less };
                list.entry(object.position).or_default().push(finding);
            }
        }
    }
    let mut positions: Vec<usize> = certain
        .iter()
        .map(|o| o.position)
        .chain(loose.keys().copied())
        .chain(boms.keys().copied())
        .chain(less.keys().copied())
        .chain(elsewhere.keys().copied())
        .collect();
    positions.sort_unstable();
    positions.dedup();
    let mut groups: Vec<ModGroup> = positions
        .into_iter()
        .map(|position| ModGroup {
            position,
            objects: certain.iter().filter(|o| o.position == position && !o.unused).cloned().collect(),
            dead: certain.iter().filter(|o| o.position == position && o.unused).cloned().collect(),
            boms: boms.remove(&position).unwrap_or_default(),
            loose: loose.remove(&position).unwrap_or_default(),
            less: less.remove(&position).unwrap_or_default(),
            elsewhere: elsewhere.remove(&position).unwrap_or_default(),
        })
        .filter(|g| !g.empty())
        .collect();
    groups.sort_by_key(|g| !g.live());
    groups
}

/// What's wrong with a finding, for the player.
fn describe(f: &Finding) -> String {
    match (f.problem, f.ctx) {
        (Problem::Unknown, Ctx::Effect) => tf!("Line {line}: {name} isn't an effect this game has", line = f.line, name = &f.name),
        (Problem::Unknown, Ctx::Trigger) => tf!("Line {line}: {name} isn't a trigger this game has", line = f.line, name = &f.name),
        (Problem::WrongKind, Ctx::Effect) => tf!("Line {line}: {name} is a trigger, used where an effect belongs", line = f.line, name = &f.name),
        (Problem::WrongKind, Ctx::Trigger) => tf!("Line {line}: {name} is an effect, used where a trigger belongs", line = f.line, name = &f.name),
        (Problem::Elsewhere, _) => tf!(
            "Line {line}: {name} looks like it comes from another mod, and no installed mod defines it",
            line = f.line,
            name = &f.name
        ),
        (Problem::Unsure, _) => tf!(
            "Line {line}: {name} isn't a setting this kind of block takes in the base game",
            line = f.line,
            name = &f.name
        ),
        (Problem::Capitalisation, _) => tf!("Line {line}: {name} has the wrong capitalisation", line = f.line, name = &f.name),
        (Problem::Bom, _) => t!("Starts with a byte-order mark (BOM); the game can't read the first entry and misreads the rest"),
        (Problem::NoEvent, _) => tf!(
            "Line {line}: fires the event {name}, which neither the game nor an enabled mod has, so nothing happens",
            line = f.line,
            name = &f.name
        ),
    }
}

/// What the model is told is wrong, one sentence per distinct name. Not
/// translated: it's part of the prompt.
fn problems_for_model(findings: &[Finding]) -> Vec<String> {
    let mut counts: Vec<(&Finding, usize)> = Vec::new();
    for f in findings {
        match counts.iter_mut().find(|(c, _)| c.name == f.name && c.ctx == f.ctx && c.problem == f.problem) {
            Some((_, n)) => *n += 1,
            None => counts.push((f, 1)),
        }
    }
    counts
        .into_iter()
        .map(|(f, n)| {
            let (kind, other) = match f.ctx {
                Ctx::Effect => ("an effect", "a trigger"),
                Ctx::Trigger => ("a trigger", "an effect"),
            };
            let what = match f.problem {
                Problem::Bom => "the file starts with a byte-order mark".to_owned(),
                Problem::Unknown => format!("`{}` isn't {kind} the current game has", f.name),
                Problem::WrongKind => format!("`{}` is {other}, used where {kind} belongs", f.name),
                Problem::Elsewhere => format!("`{}` may come from another mod; leave it", f.name),
                Problem::Unsure => format!("`{}` isn't a setting this kind of block takes in the base game (it may be fine)", f.name),
                Problem::Capitalisation => {
                    if f.siblings.is_empty() {
                        format!(
                            "`{}` has the wrong capitalisation; check the exact spelling (built-in names are lowercase)",
                            f.name
                        )
                    } else {
                        format!("`{}` has the wrong capitalisation; defined as {}", f.name, f.siblings.join(", "))
                    }
                }
                Problem::NoEvent => format!(
                    "it fires the event `{}`, which neither the game nor any enabled mod defines, so nothing happens. Its namespace defines: {}. Fire the event that was meant if one clearly fits, otherwise remove the call",
                    f.name,
                    f.siblings.join(", ")
                ),
            };
            if n > 1 { format!("{what} (used {n} times)") } else { what }
        })
        .collect()
}

/// What the model gets for each problem: one entry per distinct problem in a
/// file and object, with every line it occurs on.
fn report_problems(roots: &[Option<PathBuf>], findings: &[Finding]) -> (Vec<ai::ReportProblem>, usize) {
    struct Group {
        file: String,
        object: Option<String>,
        problem: String,
        lines: Vec<usize>,
        code: Option<String>,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut cache: HashMap<(usize, String), Option<Vec<String>>> = HashMap::new();
    for finding in findings {
        let object = finding.object.as_ref().map(|(category, key)| format!("{key} ({category})"));
        let problem = problem_text(finding);
        let index = match groups.iter().position(|g| g.file == finding.file && g.object == object && g.problem == problem) {
            Some(index) => index,
            None => {
                let code = line_of(roots, finding, &mut cache);
                groups.push(Group {
                    file: finding.file.clone(),
                    object,
                    problem,
                    lines: Vec::new(),
                    code,
                });
                groups.len() - 1
            }
        };
        let group = &mut groups[index];
        if !group.lines.contains(&finding.line) {
            if !group.lines.is_empty() {
                group.code = None;
            }
            group.lines.push(finding.line);
        }
    }
    const MOST: usize = 60;
    let more = groups.len().saturating_sub(MOST);
    groups.truncate(MOST);
    let mut problems: Vec<ai::ReportProblem> = groups
        .into_iter()
        .map(|g| {
            let mut lines = g.lines;
            lines.sort_unstable();
            ai::ReportProblem {
                file: g.file,
                lines,
                object: g.object,
                problem: g.problem,
                code: g.code,
            }
        })
        .collect();
    problems.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.lines.first().cmp(&b.lines.first())));
    (problems, more)
}

/// What's wrong with a finding, in one sentence for the model.
fn problem_text(f: &Finding) -> String {
    match f.problem {
        Problem::Unknown => match f.ctx {
            Ctx::Effect => format!("`{}` isn't an effect this version of the game has", f.name),
            Ctx::Trigger => format!("`{}` isn't a trigger this version of the game has", f.name),
        },
        Problem::WrongKind => match f.ctx {
            Ctx::Effect => format!("`{}` is a trigger, used where an effect belongs", f.name),
            Ctx::Trigger => format!("`{}` is an effect, used where a trigger belongs", f.name),
        },
        Problem::Elsewhere => format!("`{}` looks like it comes from another mod, and no installed mod defines it", f.name),
        Problem::Unsure => format!("`{}` isn't a setting this kind of block takes in the base game, which may be fine", f.name),
        Problem::Capitalisation => {
            if f.siblings.is_empty() {
                format!(
                    "`{}` has the wrong capitalisation; check the exact spelling (built-in names are lowercase)",
                    f.name
                )
            } else {
                format!("`{}` has the wrong capitalisation; defined as {}", f.name, f.siblings.join(", "))
            }
        }
        Problem::Bom => "the file starts with a byte-order mark, which the game can't read".to_owned(),
        Problem::NoEvent => format!(
            "it fires the event `{}`, which neither the game nor an enabled mod defines, so nothing happens",
            f.name
        ),
    }
}

/// The line of the mod's file a finding is on, read once per file.
fn line_of(roots: &[Option<PathBuf>], finding: &Finding, cache: &mut HashMap<(usize, String), Option<Vec<String>>>) -> Option<String> {
    let lines = cache.entry((finding.mod_position, finding.file.clone())).or_insert_with(|| {
        let root = roots.get(finding.mod_position)?.as_ref()?;
        let text = std::fs::read(root.join(&finding.file)).ok()?;
        let text = String::from_utf8_lossy(&text);
        Some(text.trim_start_matches('\u{feff}').lines().map(str::to_owned).collect())
    });
    let line = lines.as_ref()?.get(finding.line.saturating_sub(1))?.trim();
    (!line.is_empty()).then(|| line.chars().take(200).collect())
}

/// The mod's declared version and the game version it supports, when its
/// descriptor is next to its files.
fn descriptor_versions(roots: &[Option<PathBuf>], position: usize) -> (Option<String>, Option<String>) {
    let text = roots
        .get(position)
        .and_then(Option::as_ref)
        .and_then(|root| std::fs::read_to_string(root.join("descriptor.mod")).ok());
    let Some(descriptor) = text.and_then(|text| drukhal_core::mods::Descriptor::parse(&text).ok()) else {
        return (None, None);
    };
    let non_empty = |value: String| (!value.trim().is_empty()).then_some(value);
    (non_empty(descriptor.version), non_empty(descriptor.supported_version))
}

struct LoadedCopy {
    text: String,
    line_map: Vec<Option<usize>>,
    lines: Vec<usize>,
    is_object: bool,
}

/// Reads the open item's object (or full file when no single object can be
/// extracted) along with its finding line mappings.
fn read_item_copy_with_lines(data: &Data, item: &EditableItem) -> Option<LoadedCopy> {
    let root = data.roots.get(item.position)?.as_deref()?;
    let bytes = std::fs::read(root.join(&item.file)).ok()?;
    let full = String::from_utf8_lossy(&bytes);
    let full = full.trim_start_matches('\u{feff}');
    if let Some((category, key)) = &item.object
        && let Some(extracted) = source::extract(category, key, full)
    {
        let line_map = locate_finding_line_map(full, &extracted, &item.findings);
        let mut lines: Vec<usize> = line_map.iter().copied().flatten().collect();
        lines.sort_unstable();
        lines.dedup();
        return Some(LoadedCopy {
            text: extracted,
            line_map,
            lines,
            is_object: true,
        });
    }
    let line_count = full.lines().count().max(1);
    let line_map: Vec<Option<usize>> = item.findings.iter().map(|f| f.line.checked_sub(1).filter(|&l| l < line_count)).collect();
    let mut lines: Vec<usize> = line_map.iter().copied().flatten().collect();
    lines.sort_unstable();
    lines.dedup();
    Some(LoadedCopy {
        text: full.to_owned(),
        line_map,
        lines,
        is_object: false,
    })
}

/// Maps each finding in `findings` to its 0-based line index inside `extracted`,
/// falling back to name matching when the exact snippet offset isn't found.
fn locate_finding_line_map(full_file: &str, extracted: &str, findings: &[Finding]) -> Vec<Option<usize>> {
    let full_norm = full_file.replace("\r\n", "\n");
    let ext_norm = extracted.replace("\r\n", "\n");
    let ext_lines: Vec<&str> = ext_norm.lines().collect();
    let line_count = ext_lines.len();
    let mut start_1based = None;
    if !ext_norm.is_empty() {
        let mut search_from = 0;
        while let Some(pos) = full_norm[search_from..].find(&ext_norm) {
            let abs = search_from + pos;
            let start = full_norm[..abs].bytes().filter(|&b| b == b'\n').count() + 1;
            if start_1based.is_none() {
                start_1based = Some(start);
            }
            if findings.iter().any(|f| f.line >= start && f.line < start + line_count) {
                start_1based = Some(start);
                break;
            }
            search_from = abs + ext_norm.len().max(1);
        }
    }
    findings
        .iter()
        .map(|f| {
            if let Some(start) = start_1based
                && f.line >= start
            {
                let rel = f.line - start;
                if rel < line_count {
                    return Some(rel);
                }
            }
            if !f.name.is_empty() {
                return ext_lines.iter().position(|line| line.contains(&f.name));
            }
            None
        })
        .collect()
}

/// Maps 1-based file line numbers in `findings` to sorted, deduplicated 0-based
/// line indices inside `extracted`.
#[cfg(test)]
fn locate_finding_lines(full_file: &str, extracted: &str, findings: &[Finding]) -> Vec<usize> {
    let mut out: Vec<usize> = locate_finding_line_map(full_file, extracted, findings).into_iter().flatten().collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(position: usize, name: &str, problem: Problem, object: Option<(&str, &str)>) -> Finding {
        Finding {
            mod_position: position,
            file: "common/x/a.txt".into(),
            line: 3,
            name: name.into(),
            ctx: Ctx::Effect,
            problem,
            object: object.map(|(c, k)| (c.to_owned(), k.to_owned())),
            unused: false,
            call: false,
            siblings: Vec::new(),
        }
    }

    fn library_without_disk() -> Library {
        Library {
            user_dir: PathBuf::from("user"),
            backup_dir: PathBuf::from("backups"),
            collections_path: std::env::temp_dir().join(format!("drukhal-sc-collections-{}.json", std::process::id())),
            settings_path: std::env::temp_dir().join(format!("drukhal-sc-settings-{}.json", std::process::id())),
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

    #[test]
    fn groups_by_mod_and_object_and_sorts_dead_mods_last() {
        let findings = vec![
            finding(1, "old_effect", Problem::Unknown, Some(("common/x", "a"))),
            finding(1, "typo", Problem::Capitalisation, Some(("common/x", "a"))),
            finding(0, "maybe", Problem::Unsure, None),
            finding(2, "other_mods_thing", Problem::Elsewhere, None),
        ];
        let groups = group(&findings);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].position, 1);
        assert_eq!(groups[0].objects[0].findings.len(), 2);
        assert_eq!(groups[1].position, 0, "only a loose finding");
        assert_eq!(groups[2].position, 2, "only probably-another-mod findings");
        assert!(groups[2].less.is_empty());
        assert_eq!(groups[2].elsewhere.len(), 1);
    }

    #[test]
    fn uncertain_findings_in_objects_are_moved_out() {
        let findings = vec![finding(0, "maybe", Problem::Unsure, Some(("common/x", "a")))];
        let groups = group(&findings);
        assert_eq!(groups.len(), 1);
        assert!(groups[0].objects.is_empty());
        assert_eq!(groups[0].less.len(), 1);
        assert!(groups[0].reportable().is_empty());
    }

    #[test]
    fn ignore_keys_are_tool_specific_and_stable() {
        let f = finding(0, "old_effect", Problem::Unknown, Some(("common/x", "a")));
        let key = finding_ignore_key("mod/ugc_1.mod", &f);
        assert!(key.starts_with(IGNORE_PREFIX));
        assert_eq!(key, finding_ignore_key("mod/ugc_1.mod", &f));
        assert_ne!(key, finding_ignore_key("mod/ugc_2.mod", &f));
        assert_ne!(mod_ignore_key("mod/ugc_1.mod"), object_ignore_key("mod/ugc_1.mod", "common/x", "a"));
    }

    #[test]
    fn reportable_leaves_out_dead_objects() {
        let mut f = finding(0, "gone", Problem::Unknown, Some(("common/x", "a")));
        f.unused = true;
        let group = ModGroup {
            position: 0,
            dead: vec![ObjectGroup {
                position: 0,
                category: "common/x".into(),
                key: "a".into(),
                file: f.file.clone(),
                findings: vec![f],
                unused: true,
            }],
            ..Default::default()
        };
        assert!(group.reportable().is_empty());
    }

    #[test]
    fn locate_finding_lines_maps_lines_with_crlf_and_falls_back_to_name() {
        let full = "# header\r\nother = { ok = yes }\r\nstub = {\r\n\tbad_effect = yes\r\n\tok = yes\r\n}\r\n";
        let extracted = "stub = {\n\tbad_effect = yes\n\tok = yes\n}";
        let mut f = finding(0, "bad_effect", Problem::Unknown, None);
        f.line = 4;
        assert_eq!(locate_finding_lines(full, extracted, std::slice::from_ref(&f)), vec![1]);

        let unaligned_full = "completely different source text";
        assert_eq!(locate_finding_lines(unaligned_full, extracted, &[f]), vec![1]);
    }

    #[test]
    fn inline_hunk_action_replaces_hunk_from_mod_copy() {
        let mut library = library_without_disk();
        let mod_text = "a = {\n\tbad_a = 1\n\tok = 2\n\tbad_b = 3\n}\n";
        let fixed_text = "a = {\n\tgood_a = 1\n\tok = 2\n\tgood_b = 3\n}\n";
        let mut state = State::new();
        state.open = Some(Target::Object(0, 0));
        state.mod_text = Some(mod_text.to_owned());
        state.mod_pane = Some(code_editor::Content::with_text(mod_text));
        state.review = Some(Review::new(fixed_text, mod_text, String::new(), None));

        assert_eq!(state.review.as_ref().unwrap().diff.hunks.len(), 2);
        let _ = state.update(&mut library, Message::InlineHunkAction(1));

        let review = state.review.as_ref().unwrap();
        assert_eq!(review.content.text(), "a = {\n\tbad_a = 1\n\tok = 2\n\tgood_b = 3\n}\n");
        assert_eq!(review.diff.hunks.len(), 1);
    }

    #[test]
    fn fix_stream_ignores_stale_runs_and_buffers_current() {
        let mut library = library_without_disk();
        let mut state = State::new();
        state.open = Some(Target::Object(0, 0));
        state.fixing = Some(Target::Object(0, 0));
        state.fix_run = 2;

        let _ = state.update(&mut library, Message::FixStream(1, ai::Progress::Thinking("stale".into())));
        assert!(state.ai_thinking.is_empty());

        let _ = state.update(&mut library, Message::FixStream(2, ai::Progress::Thinking("checking trigger".into())));
        assert_eq!(state.ai_thinking.latest(), "checking trigger");

        state.open = Some(Target::Object(0, 1));
        let _ = state.update(&mut library, Message::FixStream(2, ai::Progress::Thinking("wrong item".into())));
        assert_eq!(state.ai_thinking.latest(), "checking trigger");
    }

    #[test]
    fn step_finding_and_jump_wrap_and_track_cursor() {
        let mut library = library_without_disk();
        let text = (0..30).map(|i| format!("line_{i} = yes")).collect::<Vec<_>>().join("\n");
        let mut state = State::new();
        state.mod_pane = Some(code_editor::Content::with_text(&text));
        state.finding_lines = vec![4, 15, 25];

        let _ = state.update(&mut library, Message::StepFinding(1));
        assert_eq!(state.finding_cursor, Some(0));

        let _ = state.update(&mut library, Message::StepFinding(1));
        assert_eq!(state.finding_cursor, Some(1));

        let _ = state.update(&mut library, Message::StepFinding(-1));
        assert_eq!(state.finding_cursor, Some(0));

        let _ = state.update(&mut library, Message::StepFinding(-1));
        assert_eq!(state.finding_cursor, Some(2));

        let _ = state.update(&mut library, Message::JumpFinding(15));
        assert_eq!(state.finding_cursor, Some(1));
    }

    #[test]
    fn step_object_walks_visible_objects_with_filters() {
        let mut library = library_without_disk();
        let findings = vec![
            finding(0, "bad_a", Problem::Unknown, Some(("common/x", "alpha"))),
            finding(0, "bad_b", Problem::Unknown, Some(("common/x", "beta"))),
            finding(1, "bad_c", Problem::Unknown, Some(("common/y", "gamma"))),
        ];
        let groups = group(&findings);
        let docs = script_docs::Docs {
            effects: HashMap::new(),
            triggers: HashMap::new(),
            scopes: HashSet::new(),
            modifiers: HashSet::new(),
        };
        let known = script_check::known(&docs, &[]);
        let context: script_check::Context = serde_json::from_str(r#"{"version":"","anchors":{},"allowed":{}}"#).expect("empty script_check::Context");
        let data = Data {
            revision: 1,
            names: vec!["Mod One".into(), "Mod Two".into()],
            ids: vec!["mod/one.mod".into(), "mod/two.mod".into()],
            roots: vec![None, None],
            game_dir: PathBuf::new(),
            docs_outdated: false,
            findings,
            groups,
            context: Arc::new(context),
            known: Arc::new(known),
            docs: Arc::new(docs),
        };
        let mut state = State::new();
        state.data = Some(Arc::new(data));
        state.open = Some(Target::Object(0, 0));

        assert_eq!(
            state.visible_targets(&library),
            vec![Target::Object(0, 0), Target::Object(0, 1), Target::Object(1, 0)]
        );

        let _ = state.update(&mut library, Message::StepObject(1));
        assert_eq!(state.open, Some(Target::Object(0, 1)));

        let _ = state.update(&mut library, Message::StepObject(1));
        assert_eq!(state.open, Some(Target::Object(1, 0)));

        let _ = state.update(&mut library, Message::StepObject(1));
        assert_eq!(state.open, Some(Target::Object(0, 0)));

        let _ = state.update(&mut library, Message::StepObject(-1));
        assert_eq!(state.open, Some(Target::Object(1, 0)));

        // Ignored object is skipped unless show_ignored is enabled.
        library.settings.ignored.insert(object_ignore_key("mod/one.mod", "common/x", "beta"));
        assert_eq!(state.visible_targets(&library), vec![Target::Object(0, 0), Target::Object(1, 0)]);
        state.open = Some(Target::Object(0, 0));
        let _ = state.update(&mut library, Message::StepObject(1));
        assert_eq!(state.open, Some(Target::Object(1, 0)));
    }

    #[test]
    fn dead_and_less_certain_targets_open_and_step() {
        let mut library = library_without_disk();
        let mut dead_finding = finding(0, "bad_dead", Problem::Unknown, Some(("common/scripted_effects", "unused_fx")));
        dead_finding.unused = true;
        let unsure_finding = finding(0, "position", Problem::Unsure, Some(("events", "ev.1")));
        let findings = vec![dead_finding, unsure_finding];
        let groups = group(&findings);
        let docs = script_docs::Docs {
            effects: HashMap::new(),
            triggers: HashMap::new(),
            scopes: HashSet::new(),
            modifiers: HashSet::new(),
        };
        let known = script_check::known(&docs, &[]);
        let context: script_check::Context = serde_json::from_str(r#"{"version":"","anchors":{},"allowed":{}}"#).expect("empty script_check::Context");
        let data = Data {
            revision: 1,
            names: vec!["Mod One".into()],
            ids: vec!["mod/one.mod".into()],
            roots: vec![None],
            game_dir: PathBuf::new(),
            docs_outdated: false,
            findings,
            groups,
            context: Arc::new(context),
            known: Arc::new(known),
            docs: Arc::new(docs),
        };
        let mut state = State::new();
        state.data = Some(Arc::new(data));
        state.show_dead = true;
        state.show_less = true;

        assert_eq!(state.visible_targets(&library), vec![Target::Dead(0, 0), Target::Less(0, 0)]);
        let _ = state.update(&mut library, Message::Open(Target::Dead(0, 0)));
        assert!(state.open_object().is_some());
        let _ = state.update(&mut library, Message::StepObject(1));
        assert_eq!(state.open, Some(Target::Less(0, 0)));
        assert!(state.open_finding().is_some());
        assert!(state.open_editable().is_some());
    }

    #[test]
    fn elsewhere_finding_opens_object_for_hand_edit() {
        let mut library = library_without_disk();
        let mod_root = std::env::temp_dir().join(format!("drukhal-sc-elsewhere-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&mod_root);
        let rel = "common/personalities/test.txt";
        std::fs::create_dir_all(mod_root.join("common/personalities")).unwrap();
        std::fs::write(mod_root.join(rel), "test_personality = {\n\tallow = {\n\t\thas_megacorp = no\n\t}\n}\n").unwrap();

        let mut f = finding(0, "has_megacorp", Problem::Elsewhere, Some(("common/personalities", "test_personality")));
        f.file = rel.into();
        f.line = 3;
        let findings = vec![f];
        let groups = group(&findings);
        let docs = script_docs::Docs {
            effects: HashMap::new(),
            triggers: HashMap::new(),
            scopes: HashSet::new(),
            modifiers: HashSet::new(),
        };
        let known = script_check::known(&docs, &[]);
        let context: script_check::Context = serde_json::from_str(r#"{"version":"","anchors":{},"allowed":{}}"#).expect("empty script_check::Context");
        let data = Data {
            revision: 1,
            names: vec!["More AI Personalities".into()],
            ids: vec!["mod/map.mod".into()],
            roots: vec![Some(mod_root.clone())],
            game_dir: PathBuf::new(),
            docs_outdated: false,
            findings,
            groups,
            context: Arc::new(context),
            known: Arc::new(known),
            docs: Arc::new(docs),
        };
        let mut state = State::new();
        state.data = Some(Arc::new(data));
        state.show_elsewhere = true;

        let _ = state.update(&mut library, Message::Open(Target::Elsewhere(0, 0)));
        assert!(state.open_is_object);
        assert_eq!(state.finding_lines, vec![2]);

        let _ = state.update(&mut library, Message::Edit);
        assert!(state.review.is_some());

        let _ = std::fs::remove_dir_all(&mod_root);
    }

    #[test]
    fn addressed_items_move_out_of_active_and_appear_when_expanded() {
        let mut library = library_without_disk();
        let user_dir = std::env::temp_dir().join(format!("drukhal-sc-addressed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&user_dir);
        let target = patch::Target::new("test_patch", "Test");
        let mut merged_patch = patch::Patch::open(&user_dir, &target).unwrap();
        merged_patch
            .save(&user_dir, None, "common/x", "alpha", "alpha = { ok = yes }\n", Vec::new())
            .unwrap();
        library.patch = Some(merged_patch);

        let findings = vec![
            finding(0, "bad_a", Problem::Unknown, Some(("common/x", "alpha"))),
            finding(0, "bad_b", Problem::Unknown, Some(("common/x", "beta"))),
            finding(1, "bad_c", Problem::Unknown, Some(("common/y", "gamma"))),
        ];
        let groups = group(&findings);
        let docs = script_docs::Docs {
            effects: HashMap::new(),
            triggers: HashMap::new(),
            scopes: HashSet::new(),
            modifiers: HashSet::new(),
        };
        let known = script_check::known(&docs, &[]);
        let context: script_check::Context = serde_json::from_str(r#"{"version":"","anchors":{},"allowed":{}}"#).expect("empty script_check::Context");
        let data = Data {
            revision: 1,
            names: vec!["Mod One".into(), "Mod Two".into()],
            ids: vec!["mod/one.mod".into(), "mod/two.mod".into()],
            roots: vec![None, None],
            game_dir: PathBuf::new(),
            docs_outdated: false,
            findings,
            groups,
            context: Arc::new(context),
            known: Arc::new(known),
            docs: Arc::new(docs),
        };

        // `alpha` is fixed in the merged patch; ignore `beta`; only `gamma` remains active.
        library.settings.ignored.insert(object_ignore_key("mod/one.mod", "common/x", "beta"));
        let mut state = State::new();
        state.data = Some(Arc::new(data));

        assert_eq!(state.visible_targets(&library), vec![Target::Object(1, 0)]);

        let _ = state.update(&mut library, Message::ToggleAddressed);
        assert_eq!(
            state.visible_targets(&library),
            vec![Target::Object(1, 0), Target::Object(0, 0), Target::Object(0, 1)]
        );

        let _ = std::fs::remove_dir_all(&user_dir);
    }

    #[test]
    fn file_override_marks_object_and_dead_addressed() {
        let mut library = library_without_disk();
        let user_dir = std::env::temp_dir().join(format!("drukhal-sc-file-override-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&user_dir);
        let target = patch::Target::new("test_patch", "Test");
        let mut merged_patch = patch::Patch::open(&user_dir, &target).unwrap();
        merged_patch
            .save_file(&user_dir, None, "common/x/stub.txt", b"alpha = {}\n", Vec::new())
            .unwrap();
        library.patch = Some(merged_patch);

        let mut alpha = finding(0, "bad_a", Problem::Unknown, Some(("common/x", "alpha")));
        alpha.file = "common/x/stub.txt".into();
        let mut beta = finding(0, "bad_b", Problem::Unknown, Some(("common/x", "beta")));
        beta.file = "common/x/stub.txt".into();
        beta.unused = true;
        let mut gamma = finding(1, "bad_c", Problem::Unknown, Some(("common/y", "gamma")));
        gamma.file = "common/y/other.txt".into();
        let findings = vec![alpha, beta, gamma];
        let groups = group(&findings);
        let docs = script_docs::Docs {
            effects: HashMap::new(),
            triggers: HashMap::new(),
            scopes: HashSet::new(),
            modifiers: HashSet::new(),
        };
        let known = script_check::known(&docs, &[]);
        let context: script_check::Context = serde_json::from_str(r#"{"version":"","anchors":{},"allowed":{}}"#).expect("empty script_check::Context");
        let data = Data {
            revision: 1,
            names: vec!["Mod One".into(), "Mod Two".into()],
            ids: vec!["mod/one.mod".into(), "mod/two.mod".into()],
            roots: vec![None, None],
            game_dir: PathBuf::new(),
            docs_outdated: false,
            findings,
            groups,
            context: Arc::new(context),
            known: Arc::new(known),
            docs: Arc::new(docs),
        };

        let mut state = State::new();
        state.data = Some(Arc::new(data));

        assert_eq!(state.issue_count(&library), Some(1));
        assert_eq!(state.visible_targets(&library), vec![Target::Object(1, 0)]);

        let _ = state.update(&mut library, Message::ToggleAddressed);
        assert_eq!(
            state.visible_targets(&library),
            vec![Target::Object(1, 0), Target::Object(0, 0), Target::Dead(0, 0)]
        );

        let _ = std::fs::remove_dir_all(&user_dir);
    }
}
