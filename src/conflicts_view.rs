//! The Conflicts mode: the conflicts the last scan found, each one's
//! versions side by side with the one the game uses marked, and resolving
//! them into the collection's merged patch. Mod management stays in the
//! Mods mode.
//!
//! The version the game uses is the merge being built. A highlighted block
//! in another version can be added above or below the merge's matching
//! block, or replace it: from its right-click menu, or from the keyboard
//! (`[` `]` between blocks, then `A`, `B` or `R`). Comparing with the base
//! game shows what each mod changed from vanilla instead.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use drukhal_core::diff::{self, Diff};
use drukhal_core::merge::conflicts::{self, FileConflict, ObjectConflict};
use drukhal_core::merge::ignore_rules::Rules;
use drukhal_core::merge::patch::{self, Print};
use drukhal_core::merge::scan::{self, Analysis, Ignores};
use drukhal_core::merge::source::Source;
use drukhal_core::merge::ai;
use drukhal_core::merge_dialog::load as merge_dialog_load;
use iced::advanced::text::highlighter::{self, Highlighter};
use iced::futures::SinkExt;
use iced::widget::{button, column, container, mouse_area, opaque, pin, row, scrollable, space, stack, text, text_editor, text_input};
use iced::{Background, Border, Color, Element, Fill, Length, Point, Shadow, Task, Vector};

use crate::library::Library;
use crate::palette::{Palette, Rgb};
use crate::style::{MONO, alpha, c, chip, field, filled_chip, ghost, icon, icons, pill, surface};

/// The most queue rows drawn at once; search narrows the rest.
const QUEUE_LIMIT: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Queue,
    Lookup,
    Patches,
    Ignored,
    Behind,
    Order,
    Script,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    NeedsMerge,
    Simple,
    Files,
    Done,
}

impl Filter {
    const ALL: [Filter; 5] = [Filter::All, Filter::NeedsMerge, Filter::Simple, Filter::Files, Filter::Done];

    fn label(self) -> String {
        match self {
            Filter::All => t!("All"),
            Filter::NeedsMerge => t!("Needs merge"),
            Filter::Simple => t!("Simple"),
            Filter::Files => t!("Files"),
            Filter::Done => t!("Done"),
        }
    }
}

/// A conflict in the queue: an object or a file override, by index into
/// the scan's report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Item {
    Object(usize),
    File(usize),
}

/// Where a conflict stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    NeedsMerge,
    Simple,
    File,
    Done,
}

/// What the versions are compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Compare {
    /// The merge being built: what each version would add to it.
    Merge,
    /// The base game: what each mod changed.
    Base,
}

/// A run of lines that differ between a version and the merge: `src` in
/// the version, `dst` in the merge. Either can be empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub src: Range<usize>,
    pub dst: Range<usize>,
}

/// What to do with a block of another version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Above,
    Below,
    Replace,
}

/// A block: a version (by index into the sources) and one of its hunks
/// against the merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Block {
    pub version: usize,
    pub hunk: usize,
}

/// A changed hunk found by the line diff, for **Take Change**. `hunk` indexes
/// [`Diff::hunks`] of that version against the merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Change {
    version: usize,
    hunk: usize,
}

/// One object's versions, as read from disk.
pub struct Versions {
    pub item: Item,
    pub vanilla: Option<Source>,
    /// The mods' versions, in load order.
    pub sources: Vec<Source>,
    /// Each source's scanned position.
    pub positions: Vec<usize>,
    pub prints: Vec<Print>,
    /// Mods whose version couldn't be read.
    pub missing: Vec<String>,
    /// The source the game uses, and why.
    pub winner: Option<(usize, conflicts::Reason)>,
}

impl std::fmt::Debug for Versions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Versions").field("item", &self.item).field("sources", &self.sources.len()).finish()
    }
}

/// What ignoring can cover, for the ignore sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Scope {
    /// One key in the settings' `ignored` set.
    Key { key: String, label: String },
    /// An ignore rule line.
    Rule { rule: String, label: String },
}

impl Scope {
    fn label(&self) -> &str {
        match self {
            Scope::Key { label, .. } | Scope::Rule { label, .. } => label,
        }
    }
}

struct IgnoreSheet {
    scopes: Vec<(Scope, usize, String)>,
    picked: usize,
}

/// An AI merge running or finished for the selected object.
#[derive(Debug, Clone)]
enum Ai {
    Running,
    /// The model's notes on what it combined.
    Notes(String),
    /// Validation rejected the answer; the draft is kept for review and
    /// goes into the editable merge only after the player confirms it.
    Rejected { script: String, notes: String, problem: String },
    /// The player chose to use a rejected draft anyway.
    Overridden { problem: String },
    Failed(String),
}

/// What a run has streamed back so far, and how to stop it. Kept apart
/// from [`Ai`] so the reasoning stays readable after the answer arrives.
#[derive(Debug, Clone, Default)]
struct AiProgress {
    thinking: String,
    output: String,
    expanded: bool,
    cancel: Option<ai::CancelToken>,
    stopping: bool,
    /// Bumped when a selection or a new run makes an in-flight stream stale.
    run: u64,
}

impl AiProgress {
    fn words(&self) -> usize {
        self.thinking.split_whitespace().count()
    }

    /// The latest non-empty line, for the collapsed header.
    fn latest(&self) -> String {
        self.thinking
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned()
    }
}

/// One key into the pane's cached diff data. The merge text is part of the
/// key: editing it invalidates every pane's highlighting and block menu.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PaneKey {
    item: Item,
    version: usize,
    merge: String,
    compare: Compare,
    change: Option<Change>,
}

/// Everything a version pane needs to draw, computed once per key.
#[derive(Debug, Clone, Default)]
struct PaneData {
    lines: Vec<String>,
    block: Vec<Option<Block>>,
    differs: Vec<bool>,
    from_base: Vec<bool>,
    shared: Vec<bool>,
    change_lines: Vec<bool>,
    diff: Diff,
}

/// Why one line of a version pane is tinted. iced's `Highlighter` can only
/// change a line's colour (not its background), so the cached diff flags
/// above are turned into a text colour for each line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineTint {
    Plain,
    /// A line the other version doesn't have (or that another version
    /// would add to the merge).
    Differs,
    /// A line all the mods changed the same way from the base game.
    Shared,
    /// A line this mod changed from the base game.
    FromBase,
    /// A line in the currently selected difference, on either side.
    Change,
}

impl LineTint {
    fn color(self, p: &Palette) -> Option<Color> {
        match self {
            Self::Plain => None,
            Self::Differs => Some(c(p.error)),
            Self::Shared => Some(c(p.success)),
            Self::FromBase => Some(c(p.accent)),
            Self::Change => Some(c(p.warning)),
        }
    }
}

/// Turns a pane's cached diff data into one tint per line. Kept separate so
/// the colouring can be tested without a renderer.
fn line_tints(data: &PaneData, base_mode: bool) -> Vec<LineTint> {
    (0..data.lines.len())
        .map(|k| {
            if data.change_lines.get(k).copied().unwrap_or(false) {
                LineTint::Change
            } else if base_mode {
                if data.shared.get(k).copied().unwrap_or(false) {
                    LineTint::Shared
                } else if data.from_base.get(k).copied().unwrap_or(false) {
                    LineTint::FromBase
                } else {
                    LineTint::Plain
                }
            } else if data.differs.get(k).copied().unwrap_or(false) {
                LineTint::Differs
            } else {
                LineTint::Plain
            }
        })
        .collect()
}

/// The settings iced passes to [`PaneHighlighter`] whenever the diff (or
/// the selection) changes. Colours are resolved from the palette at view
/// time, so a theme change tints the same lines afresh.
#[derive(Debug, Clone, PartialEq)]
struct PaneHighlight {
    colors: Vec<Option<Color>>,
}

/// A sequential highlighter that colours whole lines from [`PaneHighlight`].
/// One span per line is enough: the diff flags in `PaneData` are per line.
#[derive(Debug, Clone)]
struct PaneHighlighter {
    colors: Vec<Option<Color>>,
    line: usize,
}

impl Highlighter for PaneHighlighter {
    type Settings = PaneHighlight;
    type Highlight = Color;
    type Iterator<'a> = std::option::IntoIter<(Range<usize>, Color)>;

    fn new(settings: &Self::Settings) -> Self {
        Self { colors: settings.colors.clone(), line: 0 }
    }

    fn update(&mut self, new_settings: &Self::Settings) {
        self.colors = new_settings.colors.clone();
        // The merge (and so the diff) changed: colour every line again.
        self.line = 0;
    }

    fn change_line(&mut self, line: usize) {
        self.line = line;
    }

    fn highlight_line(&mut self, line: &str) -> Self::Iterator<'_> {
        let color = self.colors.get(self.line).copied().flatten();
        self.line += 1;
        color.map(|color| (0..line.len(), color)).into_iter()
    }

    fn current_line(&self) -> usize {
        self.line
    }
}

/// Turns a highlight (a colour) into iced's line format. iced only changes
/// the text colour here, not the line's background.
fn pane_highlight_format(color: &Color, _theme: &iced::Theme) -> highlighter::Format<iced::Font> {
    highlighter::Format { color: Some(*color), font: None }
}

/// The version whose pane is the live merge draft. It is always the right
/// one, even when the game currently uses a version on the left.
fn editable_version(v: &Versions) -> usize {
    v.sources.len().saturating_sub(1)
}

/// The block under (or nearest to) a line of a read-only pane. A `Content`
/// only reports its cursor, so a right-click can't carry the row it hit;
/// the click or drag that placed the cursor gives us the closest block.
fn block_at_line(data: &PaneData, line: usize) -> Option<Block> {
    if let Some(block) = data.block.get(line).copied().flatten() {
        return Some(block);
    }
    data.block
        .iter()
        .enumerate()
        .filter_map(|(k, block)| block.map(|block| (k, block)))
        .min_by_key(|(k, _)| k.abs_diff(line))
        .map(|(_, block)| block)
}

/// The model's answer, with the problem that made validation reject it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiDraft {
    pub script: String,
    pub notes: String,
    pub problem: Option<String>,
}

/// Tracks the last scroll we passed on so the panes' own `on_scroll`
/// echoes don't start a loop. See [`Message::Scrolled`].
#[derive(Debug, Default)]
struct ScrollSync {
    /// The pane that caused the last scroll we propagated, and its offset.
    last: Option<(usize, f32)>,
}

impl ScrollSync {
    /// The panes to scroll to `offset` after `from` scrolled there.
    /// An echo from a pane we just scrolled is ignored.
    fn sync(&mut self, from: usize, offset: f32, panes: usize) -> Vec<usize> {
        if !offset.is_finite() {
            return Vec::new();
        }
        if let Some((source, sent)) = self.last
            && source != from
            && (sent - offset).abs() <= SCROLL_EPSILON
        {
            return Vec::new();
        }
        self.last = Some((from, offset));
        (0..panes).filter(|&n| n != from).collect()
    }

    fn reset(&mut self) {
        self.last = None;
    }
}

/// Pixels of slack when recognising a scroll echo from a pane we just moved.
const SCROLL_EPSILON: f32 = 0.5;

/// A stable id for a version pane's scrollable, so scroll commands keep
/// finding it as the merge is edited and conflicts are selected.
fn pane_id(index: usize) -> iced::widget::Id {
    iced::widget::Id::from(format!("conflicts-pane-{index}"))
}

fn reasoning_id() -> iced::widget::Id {
    iced::widget::Id::from("conflicts-ai-reasoning")
}

pub struct State {
    analysis: Option<Arc<Analysis>>,
    scanning: bool,
    /// The conflicts not ignored, in the scan's order.
    queue: Vec<Item>,
    selected: Option<Item>,
    view: View,
    filter: Filter,
    search: String,
    /// Whether the Done section at the bottom of the queue is open.
    done_open: bool,
    versions: Option<Arc<Versions>>,
    loading: bool,
    /// The merge being built, by line, once edited; until then it's the
    /// version the game uses.
    merged: Option<Vec<String>>,
    undo: Vec<Option<Vec<String>>>,
    compare: Compare,
    menu: Option<(Block, Point)>,
    focus: Option<Block>,
    /// Keeps the version panes' vertical scroll in step.
    scroll: ScrollSync,
    /// The diff hunk Take Change works on, kept in step with `focus`.
    change: Option<Change>,
    /// While the external tool is running, its action is disabled.
    tool_running: bool,
    ignore: Option<IgnoreSheet>,
    ai: Option<Ai>,
    /// The reasoning streamed by the current (or last) AI run.
    ai_progress: AiProgress,
    /// Whether the merge pane is being edited in place.
    editing: bool,
    /// The right-hand pane's live merge draft.
    merge_editor: text_editor::Content,
    /// The read-only versions' buffers: `TextEditor` needs a `Content` to
    /// hold the selection, even when no edits are allowed.
    source_editors: Vec<text_editor::Content>,
    /// Diff and highlight data, cached by what it was computed from.
    panes: RefCell<HashMap<PaneKey, Arc<PaneData>>>,
    merging_simple: bool,
    lookup: String,
    ignore_rules: crate::ignore_rules_view::State,
    behind: crate::behind_view::State,
    order: crate::order_check_view::State,
    script: crate::script_check_view::State,
}

#[derive(Debug, Clone)]
pub enum Message {
    View(View),
    Filter(Filter),
    Search(String),
    /// Right-clicked a read-only version pane, by source index.
    OpenMenuAt(usize),
    /// Open or close the Done section at the bottom of the queue.
    ToggleDone,
    Scan,
    Scanned(Arc<Analysis>),
    Select(Item),
    Step(isize),
    Loaded(Arc<Versions>),
    Compare(Compare),
    CloseMenu,
    /// A version pane scrolled: `(pane, vertical offset in pixels)`.
    Scrolled(usize, f32),
    Apply(Op, Block),
    StepBlock(isize),
    ApplyFocused(Op),
    /// Cycle through the line-diff hunks (Alt+Up / Alt+Down).
    StepChange(isize),
    /// Copy the selected hunk from its version into the merge.
    TakeChange,
    /// Merge two versions in the tool from Preferences → Merging.
    MergeTool,
    MergeToolDone(Item, String, Result<Option<String>, String>),
    Undo,
    Reset,
    SaveMerge,
    /// Save one mod's version (by source index) as the resolution.
    Keep(usize),
    /// Save one mod's copy of an overridden file (by scanned position).
    KeepFile(usize),
    MergeAi,
    AiDone(Item, u64, Result<AiDraft, String>),
    /// A piece of the model's reasoning or answer, as it arrives.
    AiStream(Item, u64, ai::Progress),
    /// Stop the in-flight AI request.
    AiStop,
    /// Show or hide the model's reasoning.
    ToggleAiReasoning,
    /// Put a rejected AI draft into the merge, with the player's consent.
    UseAiAnyway,
    /// Load a rejected draft into the editor so it can be fixed in place.
    EditByHand,
    /// The right-hand merge editor changed: feed its text back into the
    /// merge review.
    MergeAction(text_editor::Action),
    /// A read-only pane's selection or scroll changed. Editing actions are
    /// dropped, so its text can be selected and copied but never changed.
    PaneAction(usize, text_editor::Action),
    /// Throw away a rejected draft and go back to the plain view.
    DiscardAiDraft,
    OpenIgnore,
    PickScope(usize),
    ConfirmIgnore,
    CloseIgnore,
    UnignoreKey(String),
    UnignoreRule(String),
    /// Resolve every simple conflict not merged yet, as its verdict says.
    MergeSimple,
    SimpleReady(Arc<Vec<Resolution>>),
    /// Patches view actions, by index into the library's stale list or,
    /// for removal, the merge itself.
    RemoveMerge(Option<(String, String)>, String),
    KeepMerge(usize),
    UpdatePick(usize),
    /// Open a merge from the patch in the queue.
    OpenMerge(Option<(String, String)>, String),
    Lookup(String),
    /// Open the ignore rules editor.
    OpenRules,
    /// Open the rule builder from a conflict's folder and winning mod.
    OpenRuleBuilder { folder: Option<String>, position: Option<usize> },
    IgnoreRules(crate::ignore_rules_view::Message),
    Behind(crate::behind_view::Message),
    Order(crate::order_check_view::Message),
    Script(crate::script_check_view::Message),
    /// Close whatever a tool has open over the page.
    CloseSheet,
}

/// A resolution worked out off the UI thread: category, key, the script
/// to save, and the fingerprints of what it came from.
pub type Resolution = (String, String, String, Vec<Print>);

/// What happened, for the app's status line.
pub type Notice = Option<(String, bool)>;

impl State {
    pub fn new() -> Self {
        Self {
            analysis: None,
            scanning: false,
            queue: Vec::new(),
            selected: None,
            view: View::Queue,
            filter: Filter::All,
            search: String::new(),
            done_open: false,
            versions: None,
            loading: false,
            merged: None,
            undo: Vec::new(),
            compare: Compare::Merge,
            menu: None,
            focus: None,
            scroll: ScrollSync::default(),
            change: None,
            tool_running: false,
            ignore: None,
            ai: None,
            ai_progress: AiProgress::default(),
            editing: false,
            merge_editor: text_editor::Content::new(),
            source_editors: Vec::new(),
            panes: RefCell::new(HashMap::new()),
            merging_simple: false,
            lookup: String::new(),
            ignore_rules: crate::ignore_rules_view::State::new(),
            behind: crate::behind_view::State::new(),
            order: crate::order_check_view::State::new(),
            script: crate::script_check_view::State::new(),
        }
    }

    /// Whether the last scan no longer describes the load order.
    pub fn stale(&self, library: &Library) -> bool {
        !self.scanning && self.analysis.as_ref().is_none_or(|a| a.revision != library.state.revision)
    }

    pub fn has_sheet(&self) -> bool {
        self.ignore.is_some() || self.ignore_rules.has_sheet() || self.behind.has_sheet()
    }

    /// Whether the current view has a field the keyboard is typing in, so
    /// the app's shortcuts stay out of the way.
    pub fn takes_text_input(&self) -> bool {
        self.editing || matches!(self.view, View::Behind | View::Script) || self.ignore_rules.takes_text_input()
    }

    /// While editing the merge, the single-letter block shortcuts must stay
    /// out of the text editor's way, but Ctrl+S/Z/Y still work.
    pub fn editing_merge(&self) -> bool {
        self.editing
    }

    /// Starts reading what a tool needs, once per scan. Nothing happens
    /// until the load order has been scanned.
    fn load_tool(&mut self, library: &mut Library) -> Task<Message> {
        let Some(analysis) = self.analysis.clone() else { return Task::none() };
        match self.view {
            View::Behind => self.behind.load(library, &analysis).map(Message::Behind),
            View::Order => self.order.load(&analysis).map(Message::Order),
            View::Script => self.script.load(library, &analysis).map(Message::Script),
            _ => Task::none(),
        }
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Notice) {
        let mut notice = None;
        let task = match message {
            Message::View(v) => {
                self.view = v;
                self.load_tool(library)
            }
            Message::Filter(f) => {
                self.filter = f;
                Task::none()
            }
            Message::Search(s) => {
                self.search = s;
                Task::none()
            }
            Message::ToggleDone => {
                self.done_open = !self.done_open;
                Task::none()
            }
            Message::Scan => self.scan(library),
            Message::Scanned(analysis) => {
                self.scanning = false;
                library.analysis = Some(analysis.clone());
                library.check_stale();
                self.analysis = Some(analysis);
                self.rebuild(library);
                self.behind.reset();
                self.order.reset();
                self.script.reset();
                let keep = self.selected.filter(|s| self.queue.contains(s));
                self.selected = None;
                let select = match keep.or_else(|| self.first_open(library)) {
                    Some(item) => self.select(library, item),
                    None => Task::none(),
                };
                Task::batch([select, self.load_tool(library)])
            }
            Message::Select(item) => {
                self.view = View::Queue;
                self.select(library, item)
            }
            Message::Step(by) => {
                let shown = self.visible(library);
                match self.selected.and_then(|s| shown.iter().position(|&i| i == s)) {
                    Some(at) if !shown.is_empty() => self.select(library, shown[(at as isize + by).rem_euclid(shown.len() as isize) as usize]),
                    _ => shown.first().map_or_else(Task::none, |&i| self.select(library, i)),
                }
            }
            Message::Loaded(versions) => {
                if Some(versions.item) == self.selected {
                    self.loading = false;
                    self.scroll.reset();
                    // A merge already in the patch is what's edited.
                    match (versions.item, &self.analysis) {
                        (Item::Object(i), Some(a)) => {
                            let c = &a.report.objects[i];
                            self.merged = library.patch.as_ref().and_then(|p| p.get(&c.category, &c.key)).map(|m| m.script.lines().map(str::to_owned).collect());
                        }
                        (Item::File(i), Some(a)) => {
                            let path = &a.report.files[i].path;
                            self.merged = library.patch.as_ref().filter(|p| p.get_file(path).is_some()).and_then(|p| p.read_file(path).ok()).map(|t| t.lines().map(str::to_owned).collect());
                        }
                        _ => {}
                    }
                    // The right-hand pane is editable as soon as it opens:
                    // start from the game's copy or the saved merge. The
                    // left one keeps the version the game actually uses.
                    self.source_editors = versions.sources.iter().map(|s| text_editor::Content::with_text(&s.text)).collect();
                    self.versions = Some(versions);
                    self.editing = true;
                    self.merge_editor = text_editor::Content::with_text(&self.merge_lines().join("\n"));
                    self.refocus();
                }
                Task::none()
            }
            Message::Compare(c) => {
                self.compare = c;
                // Panes may come and go (the base game's), so their indices change.
                self.scroll.reset();
                Task::none()
            }
            Message::OpenMenuAt(n) => {
                // The TextEditor only tells us where its cursor is, so use
                // the block at (or nearest to) that line.
                let block = self.source_editors.get(n).and_then(|editor| {
                    let line = editor.cursor().position.line;
                    block_at_line(&self.pane_data_for(n), line)
                });
                if let Some(block) = block {
                    return (self.open_block_menu(block), None);
                }
                Task::none()
            }
            Message::CloseMenu => {
                self.menu = None;
                Task::none()
            }
            Message::Scrolled(pane, offset) => {
                // Only the base game's reference pane is still a
                // `scrollable`; the version panes scroll their own buffers.
                let panes = self.versions.as_ref().map_or(0, |v| v.sources.len() + usize::from(self.compare == Compare::Base && v.vanilla.is_some()));
                Task::batch(self.scroll.sync(pane, offset, panes).into_iter().map(|other| {
                    iced::widget::operation::scroll_to(pane_id(other), iced::widget::operation::AbsoluteOffset { x: None, y: Some(offset) })
                }))
            }
            Message::Apply(op, block) => {
                self.menu = None;
                self.apply(op, block);
                Task::none()
            }
            Message::StepBlock(by) => {
                let blocks = self.blocks();
                self.focus = if blocks.is_empty() {
                    None
                } else {
                    let at = self.focus.and_then(|f| blocks.iter().position(|b| *b == f));
                    Some(blocks[match at {
                        Some(at) => (at as isize + by).rem_euclid(blocks.len() as isize) as usize,
                        None if by < 0 => blocks.len() - 1,
                        None => 0,
                    }])
                };
                self.change = self.focus.and_then(|f| self.change_from_block(f));
                Task::none()
            }
            Message::ApplyFocused(op) => {
                if let Some(block) = self.focus.filter(|b| self.blocks().contains(b)) {
                    self.apply(op, block);
                }
                Task::none()
            }
            Message::StepChange(by) => {
                let changes = self.changes();
                self.change = if changes.is_empty() {
                    None
                } else {
                    let at = self.change.and_then(|c| changes.iter().position(|&x| x == c));
                    Some(changes[match at {
                        Some(at) => (at as isize + by).rem_euclid(changes.len() as isize) as usize,
                        None if by < 0 => changes.len() - 1,
                        None => 0,
                    }])
                };
                // Keep Add Above/Below/Replace pointed at the same difference.
                self.focus = self.change.and_then(|c| self.block_from_change(c));
                Task::none()
            }
            Message::TakeChange => {
                if let (Some(change), Some(v)) = (self.change, self.versions.as_ref()) {
                    let merge = self.merge_lines().join("\n");
                    if let Some(source) = v.sources.get(change.version)
                        && let Some(taken) = take_change(&merge, &source.text, change.hunk)
                    {
                        self.set_merged(&taken, true);
                    }
                }
                Task::none()
            }
            Message::MergeTool => {
                let (task, n) = self.merge_tool(library);
                notice = n;
                task
            }
            Message::MergeToolDone(item, tool, result) => {
                self.tool_running = false;
                if Some(item) == self.selected {
                    match result {
                        Ok(Some(merged)) => match self.validate_tool_result(item, &merged) {
                            Ok(text) => {
                                self.set_merged(&text, true);
                                notice = Some((t!("The merge tool's result is ready to review; save it to keep it"), false));
                            }
                            Err(e) => notice = Some((e, true)),
                        },
                        Ok(None) => notice = Some((tf!("{tool} was closed without saving, so nothing changed", tool = tool.as_str()), false)),
                        Err(e) => notice = Some((e, true)),
                    }
                }
                Task::none()
            }
            Message::Undo => {
                if let Some(before) = self.undo.pop() {
                    self.merged = before;
                    self.refocus();
                    self.sync_editor();
                }
                Task::none()
            }
            Message::Reset => {
                self.undo.push(self.merged.take());
                self.refocus();
                self.sync_editor();
                Task::none()
            }
            Message::SaveMerge => {
                if matches!(self.ai, Some(Ai::Rejected { .. })) {
                    notice = Some((t!("This result failed validation. Use It Anyway to save it, or fix it by hand."), true));
                    return (Task::none(), notice);
                }
                let (Some(versions), Some(item)) = (self.versions.clone(), self.selected) else { return (Task::none(), None) };
                let Some(analysis) = self.analysis.clone() else { return (Task::none(), None) };
                let text = self.merge_lines().join("\n");
                let saved = match item {
                    Item::Object(i) => {
                        let c = &analysis.report.objects[i];
                        drukhal_core::merge_dialog::validate(&c.category, &c.key, &text).and_then(|script| library.save_merge(&c.category, &c.key, &script, versions.prints.clone()))
                    }
                    Item::File(i) => {
                        let path = &analysis.report.files[i].path;
                        // A confirmed AI draft may lack a mod's additions;
                        // the player chose it. Still check syntax and shape.
                        let sources: &[Source] = if matches!(self.ai, Some(Ai::Overridden { .. })) { &[] } else { &versions.sources };
                        let checked = drukhal_core::merge::validate::validate_file(path, &text, versions.vanilla.as_ref(), sources, None);
                        match checked.error_summary() {
                            Some(problems) => Err(problems),
                            None => library.save_file_merge(path, format!("{}\n", text.trim_end()).as_bytes(), versions.prints.clone()),
                        }
                    }
                };
                match saved {
                    Ok(message) => {
                        notice = Some((message, false));
                        self.next_open(library)
                    }
                    Err(e) => {
                        notice = Some((e, true));
                        Task::none()
                    }
                }
            }
            Message::Keep(n) => {
                if let (Some(versions), Some(Item::File(_))) = (&self.versions, self.selected)
                    && let Some(&position) = versions.positions.get(n)
                {
                    return self.update(library, Message::KeepFile(position));
                }
                let (Some(versions), Some(Item::Object(i))) = (self.versions.clone(), self.selected) else { return (Task::none(), None) };
                let Some(analysis) = self.analysis.clone() else { return (Task::none(), None) };
                let c = &analysis.report.objects[i];
                let Some(source) = versions.sources.get(n) else { return (Task::none(), None) };
                match library.save_merge(&c.category, &c.key, &source.text, versions.prints.clone()) {
                    Ok(message) => {
                        notice = Some((message, false));
                        self.next_open(library)
                    }
                    Err(e) => {
                        notice = Some((e, true));
                        Task::none()
                    }
                }
            }
            Message::KeepFile(position) => {
                let (Some(analysis), Some(Item::File(i))) = (self.analysis.clone(), self.selected) else { return (Task::none(), None) };
                let f = &analysis.report.files[i];
                let mods: Vec<patch::SourceMod> = f.mods.iter().filter_map(|&m| Some((analysis.ids[m].clone(), analysis.names[m].clone(), analysis.roots[m].clone()?))).collect();
                let prints = patch::file_prints(&f.path, library.game_dir().as_deref(), &mods);
                let read = analysis.roots[position].as_ref().map(|root| std::fs::read(root.join(&f.path)));
                match read {
                    Some(Ok(bytes)) => match library.save_file_merge(&f.path, &bytes, prints) {
                        Ok(message) => {
                            notice = Some((message, false));
                            self.next_open(library)
                        }
                        Err(e) => {
                            notice = Some((e, true));
                            Task::none()
                        }
                    },
                    Some(Err(e)) => {
                        notice = Some((tf!("Could not read {file}: {error}", file = f.path.as_str(), error = e), true));
                        Task::none()
                    }
                    None => Task::none(),
                }
            }
            Message::MergeAi => self.merge_ai(library),
            Message::AiDone(item, run, result) => {
                if run == self.ai_progress.run && Some(item) == self.selected {
                    self.ai_progress.cancel = None;
                    if !self.ai_progress.stopping {
                        match result {
                            Ok(draft) => match draft.problem {
                                None => {
                                    self.set_merged(&draft.script, true);
                                    self.ai = Some(Ai::Notes(draft.notes));
                                }
                                // Don't put a rejected answer in the
                                // editor: it needs an explicit choice.
                                Some(problem) => self.ai = Some(Ai::Rejected { script: draft.script, notes: draft.notes, problem }),
                            },
                            Err(e) => self.ai = Some(Ai::Failed(if e == "Cancelled" { t!("AI merge stopped") } else { e })),
                        }
                    }
                }
                Task::none()
            }
            Message::AiStream(item, run, progress) => {
                if run == self.ai_progress.run && Some(item) == self.selected {
                    match progress {
                        ai::Progress::Thinking(text) => self.ai_progress.thinking.push_str(&text),
                        ai::Progress::Output(text) => self.ai_progress.output.push_str(&text),
                    }
                    if self.ai_progress.thinking.len() > 200_000 {
                        let mut text = std::mem::take(&mut self.ai_progress.thinking);
                        let from = text.len() - 100_000;
                        let at = (from..).find(|&i| text.is_char_boundary(i)).unwrap_or(from);
                        self.ai_progress.thinking = text.split_off(at);
                    }
                }
                Task::none()
            }
            Message::AiStop => {
                if let Some(cancel) = self.ai_progress.cancel.take() {
                    cancel.cancel();
                    self.ai_progress.stopping = true;
                    self.ai = Some(Ai::Failed(t!("AI merge stopped")));
                }
                Task::none()
            }
            Message::ToggleAiReasoning => {
                self.ai_progress.expanded = !self.ai_progress.expanded;
                if self.ai_progress.expanded {
                    iced::widget::operation::scroll_to(reasoning_id(), iced::widget::operation::AbsoluteOffset { x: None, y: Some(f32::MAX) })
                } else {
                    Task::none()
                }
            }
            Message::UseAiAnyway => {
                if let Some(Ai::Rejected { script, problem, .. }) = self.ai.clone() {
                    self.set_merged(&script, true);
                    self.ai = Some(Ai::Overridden { problem });
                }
                Task::none()
            }
            Message::EditByHand => {
                // A rejected draft isn't in the merge yet; load it so the
                // player can fix it where it is and then save normally.
                if let Some(Ai::Rejected { script, notes, .. }) = self.ai.clone() {
                    self.undo.push(self.merged.clone());
                    self.merged = Some(edited_merge_lines(&script));
                    self.ai = Some(Ai::Notes(notes));
                    notice = Some((t!("The rejected draft is in the editor. Fix it, then save it."), false));
                }
                self.editing = true;
                self.merge_editor = text_editor::Content::with_text(&self.merge_lines().join("\n"));
                self.refocus();
                Task::none()
            }
            Message::MergeAction(action) => {
                if self.editing {
                    let lines = match action {
                        text_editor::Action::Scroll { lines } => Some(lines),
                        _ => None,
                    };
                    self.merge_editor.perform(action);
                    let text = self.merge_editor.text();
                    self.merged = Some(edited_merge_lines(&text));
                    self.refocus();
                    if let Some(lines) = lines {
                        self.scroll_editors(self.editable_pane(), lines);
                    }
                }
                Task::none()
            }
            Message::PaneAction(n, action) => {
                // Copy, select and move are fine; edits are not. iced's
                // `TextEditor` publishes edits as actions instead of changing
                // the buffer itself, so dropping them here keeps this pane
                // read-only while selection and Ctrl+C still work.
                if action.is_edit() || n == self.editable_pane() {
                    return (Task::none(), None);
                }
                let lines = match action {
                    text_editor::Action::Scroll { lines } => Some(lines),
                    _ => None,
                };
                if let Some(editor) = self.source_editors.get_mut(n) {
                    editor.perform(action);
                }
                if let Some(lines) = lines {
                    self.scroll_editors(n, lines);
                }
                Task::none()
            }
            Message::DiscardAiDraft => {
                if matches!(self.ai, Some(Ai::Rejected { .. })) {
                    self.ai = None;
                }
                Task::none()
            }
            Message::OpenIgnore => {
                self.open_ignore(library);
                Task::none()
            }
            Message::OpenRules => {
                if let Some(a) = self.analysis.as_deref() {
                    self.ignore_rules.open_editor(library, a);
                }
                Task::none()
            }
            Message::OpenRuleBuilder { folder, position } => {
                if let Some(a) = self.analysis.as_deref() {
                    self.ignore_rules.open_builder(a, folder.as_deref(), position);
                }
                Task::none()
            }
            Message::IgnoreRules(m) => {
                let before = (library.settings.ignore_rules.clone(), library.settings.show_dependency_conflicts);
                let (task, n) = self.ignore_rules.update(library, self.analysis.as_deref(), m);
                notice = n;
                if before != (library.settings.ignore_rules.clone(), library.settings.show_dependency_conflicts) {
                    self.rebuild(library);
                    if self.selected.is_some_and(|s| !self.queue.contains(&s)) {
                        self.selected = None;
                        if let Some(next) = self.first_open(library) {
                            return (Task::batch([task.map(Message::IgnoreRules), self.select(library, next)]), notice);
                        }
                    }
                }
                task.map(Message::IgnoreRules)
            }
            Message::PickScope(i) => {
                if let Some(sheet) = &mut self.ignore {
                    sheet.picked = i;
                }
                Task::none()
            }
            Message::ConfirmIgnore => {
                if let Some(sheet) = self.ignore.take() {
                    let result = match sheet.scopes.into_iter().nth(sheet.picked).map(|s| s.0) {
                        Some(Scope::Key { key, .. }) => library.ignore(Some(key), None),
                        Some(Scope::Rule { rule, .. }) => library.ignore(None, Some(rule)),
                        None => Ok(()),
                    };
                    if let Err(e) = result {
                        notice = Some((e, true));
                    }
                    self.rebuild(library);
                    if self.selected.is_some_and(|s| !self.queue.contains(&s)) {
                        self.selected = None;
                        if let Some(next) = self.first_open(library) {
                            return (self.select(library, next), notice);
                        }
                    }
                }
                Task::none()
            }
            Message::CloseIgnore => {
                self.ignore = None;
                Task::none()
            }
            Message::UnignoreKey(key) => {
                if let Err(e) = library.unignore(Some(&key), None) {
                    notice = Some((e, true));
                }
                self.rebuild(library);
                Task::none()
            }
            Message::UnignoreRule(rule) => {
                if let Err(e) = library.unignore(None, Some(&rule)) {
                    notice = Some((e, true));
                }
                self.rebuild(library);
                Task::none()
            }
            Message::MergeSimple => self.merge_simple(library),
            Message::Lookup(s) => {
                self.lookup = s;
                Task::none()
            }
            Message::Behind(m) => {
                let (task, n) = self.behind.update(library, m);
                notice = n;
                task.map(Message::Behind)
            }
            Message::Order(m) => {
                let before = library.state.revision;
                let (task, n) = self.order.update(library, m);
                notice = n;
                // Moving a mod changes the load order, so the queue no
                // longer describes it: scan again to keep both right.
                let rescan = if library.state.revision != before { self.scan(library) } else { Task::none() };
                Task::batch([task.map(Message::Order), rescan])
            }
            Message::Script(m) => {
                let (task, n) = self.script.update(library, m);
                notice = n;
                task.map(Message::Script)
            }
            Message::CloseSheet => {
                self.script.close_sheet();
                self.ignore_rules.close_sheet();
                self.behind.close_sheet();
                Task::none()
            }
            Message::SimpleReady(resolved) => {
                let mut saved = 0;
                for (category, key, script, prints) in resolved.iter() {
                    match library.save_merge(category, key, script, prints.clone()) {
                        Ok(_) => saved += 1,
                        Err(e) => {
                            notice = Some((e, true));
                            break;
                        }
                    }
                }
                if notice.is_none() {
                    notice = Some((tnf!("Merged {count} simple conflict into the patch", "Merged {count} simple conflicts into the patch", count = saved), false));
                }
                self.merging_simple = false;
                Task::none()
            }
            Message::RemoveMerge(object, path) => {
                notice = Some(match library.remove_merge(object.as_ref(), &path) {
                    Ok(m) => (m, false),
                    Err(e) => (e, true),
                });
                Task::none()
            }
            Message::KeepMerge(at) => {
                if let Some(stale) = library.stale.get(at).cloned() {
                    let prints = self.current_prints(library, &stale);
                    notice = Some(match prints.and_then(|prints| library.keep_merge(&stale, prints)) {
                        Ok(m) => (m, false),
                        Err(e) => (e, true),
                    });
                }
                Task::none()
            }
            Message::UpdatePick(at) => {
                if let Some(stale) = library.stale.get(at).cloned() {
                    notice = Some(match library.update_pick(&stale) {
                        Ok(m) => (m, false),
                        Err(e) => (e, true),
                    });
                }
                Task::none()
            }
            Message::OpenMerge(object, path) => {
                let Some(a) = self.analysis.clone() else { return (Task::none(), None) };
                let item = match &object {
                    Some((category, key)) => a.report.objects.iter().position(|c| &c.category == category && &c.key == key).map(Item::Object),
                    None => a.report.files.iter().position(|f| f.path.eq_ignore_ascii_case(&path)).map(Item::File),
                };
                match item {
                    Some(item) => {
                        self.view = View::Queue;
                        self.filter = Filter::All;
                        self.search.clear();
                        if !self.queue.contains(&item) {
                            notice = Some((t!("This conflict is ignored; it's shown anyway"), false));
                        }
                        self.select(library, item)
                    }
                    None => {
                        notice = Some((t!("Its mods don't conflict over it any more. Remove it from the patch, or enable them and rescan."), true));
                        Task::none()
                    }
                }
            }
        };
        (task, notice)
    }

    /// Scans the load order in the background.
    pub fn scan(&mut self, library: &Library) -> Task<Message> {
        if self.scanning {
            return Task::none();
        }
        self.scanning = true;
        let mods = library.state.mods.clone();
        let enabled = library.state.enabled.clone();
        let revision = library.state.revision;
        let languages = library.settings.game.languages(&library.user_dir);
        let game_dir = library.game_dir();
        let version = library.game_version().map(str::to_owned);
        Task::perform(
            async move { tokio::task::spawn_blocking(move || scan::run(&mods, &enabled, revision, &languages, game_dir.as_deref(), version.as_deref())).await },
            |result| match result {
                Ok(analysis) => Message::Scanned(Arc::new(analysis)),
                // A panicking scan is a bug; show an empty result rather than hang.
                Err(_) => Message::Scanned(Arc::new(Analysis { revision: 0, names: Vec::new(), ids: Vec::new(), roots: Vec::new(), report: Default::default(), simple: Default::default(), depends_on: Vec::new(), seconds: 0.0 })),
            },
        )
    }

    /// The conflicts the settings don't hide, again.
    fn rebuild(&mut self, library: &Library) {
        let Some(a) = &self.analysis else { return };
        let rules = Rules::parse(&library.settings.ignore_rules);
        let ignores = Ignores { keys: &library.settings.ignored, rules: &rules, names: &a.names, dependencies: (!library.settings.show_dependency_conflicts).then_some(&a.depends_on[..]) };
        self.queue = (0..a.report.objects.len()).filter(|&i| !ignores.object(&a.report.objects[i])).map(Item::Object).chain((0..a.report.files.len()).filter(|&i| !ignores.file(&a.report.files[i])).map(Item::File)).collect();
    }

    fn status(&self, library: &Library, item: Item) -> Status {
        let Some(a) = &self.analysis else { return Status::NeedsMerge };
        match item {
            Item::Object(i) => {
                let c = &a.report.objects[i];
                if library.merged(&c.category, &c.key) {
                    Status::Done
                } else if a.simple.contains_key(&i) {
                    Status::Simple
                } else {
                    Status::NeedsMerge
                }
            }
            Item::File(i) => {
                if library.merged_file(&a.report.files[i].path) {
                    Status::Done
                } else {
                    Status::File
                }
            }
        }
    }

    /// The queue as filtered and searched, with Done items last.
    fn shown(&self, library: &Library) -> Vec<Item> {
        let Some(a) = &self.analysis else { return Vec::new() };
        let query = self.search.trim().to_lowercase();
        let mut shown: Vec<Item> = self
            .queue
            .iter()
            .copied()
            .filter(|&item| {
                let status = self.status(library, item);
                let by_filter = match self.filter {
                    Filter::All => true,
                    Filter::NeedsMerge => status == Status::NeedsMerge,
                    Filter::Simple => status == Status::Simple,
                    Filter::Files => matches!(item, Item::File(_)),
                    Filter::Done => status == Status::Done,
                };
                by_filter
                    && (query.is_empty()
                        || match item {
                            Item::Object(i) => {
                                let c = &a.report.objects[i];
                                c.key.to_lowercase().contains(&query) || c.category.to_lowercase().contains(&query)
                            }
                            Item::File(i) => a.report.files[i].path.to_lowercase().contains(&query),
                        })
            })
            .collect();
        // Stable: the open ones keep the scan's order, then the Done ones.
        shown.sort_by_key(|&item| self.status(library, item) == Status::Done);
        shown
    }

    /// Whether the Done rows are on screen.
    fn done_expanded(&self) -> bool {
        self.filter == Filter::Done || self.done_open
    }

    /// What the keyboard can step through: the rows actually drawn.
    fn visible(&self, library: &Library) -> Vec<Item> {
        let shown = self.shown(library);
        if self.done_expanded() {
            shown
        } else {
            shown.into_iter().filter(|&item| self.status(library, item) != Status::Done).collect()
        }
    }

    fn first_open(&self, library: &Library) -> Option<Item> {
        self.queue.iter().copied().find(|&i| self.status(library, i) != Status::Done).or_else(|| self.queue.first().copied())
    }

    /// After resolving one: the next conflict not done yet.
    fn next_open(&mut self, library: &Library) -> Task<Message> {
        let start = self.selected.and_then(|s| self.queue.iter().position(|&i| i == s)).map_or(0, |p| p + 1);
        let n = self.queue.len();
        let next = (0..n).map(|k| self.queue[(start + k) % n.max(1)]).find(|&i| self.status(library, i) != Status::Done);
        match next {
            Some(item) => self.select(library, item),
            None => Task::none(),
        }
    }

    fn select(&mut self, library: &Library, item: Item) -> Task<Message> {
        if self.selected == Some(item) && (self.versions.is_some() || self.loading) {
            return Task::none();
        }
        self.selected = Some(item);
        self.versions = None;
        self.merged = None;
        self.undo.clear();
        self.menu = None;
        self.focus = None;
        self.scroll.reset();
        self.change = None;
        self.tool_running = false;
        self.ai = None;
        // An in-flight stream belongs to the old conflict: stop listening.
        let run = self.ai_progress.run.wrapping_add(1);
        self.ai_progress = AiProgress { run, ..AiProgress::default() };
        self.editing = false;
        self.merge_editor = text_editor::Content::new();
        self.source_editors.clear();
        let Some(a) = self.analysis.clone() else { return Task::none() };
        if let Item::File(i) = item
            && !drukhal_core::merge::file_merge::mergeable(&a.report.files[i].path)
        {
            // Not text the editor can merge (images, sounds…): keep one copy.
            self.loading = false;
            return Task::none();
        }
        self.loading = true;
        let game_dir = library.game_dir();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || match item {
                    Item::Object(i) => load_versions(&a, i, game_dir),
                    Item::File(i) => load_file_versions(&a, i, game_dir),
                })
                .await
            },
            move |r| match r {
            Ok(v) => Message::Loaded(Arc::new(v)),
            Err(_) => Message::Loaded(Arc::new(Versions { item, vanilla: None, sources: Vec::new(), positions: Vec::new(), prints: Vec::new(), missing: Vec::new(), winner: None })),
            },
        )
    }

    /// Replaces the merge with new text, remembering one undo step for a
    /// discrete action (a block apply, an AI answer, a pasted draft).
    fn set_merged(&mut self, text: &str, remember: bool) {
        if remember {
            self.undo.push(self.merged.clone());
        }
        self.merged = Some(edited_merge_lines(text));
        self.refocus();
        self.sync_editor();
    }

    /// Keeps the editor's buffer in step with changes made outside it.
    fn sync_editor(&mut self) {
        if self.editing {
            self.merge_editor = text_editor::Content::with_text(&self.merge_lines().join("\n"));
        }
    }

    /// The selected object's merge so far.
    fn merge_lines(&self) -> Vec<String> {
        if let Some(m) = &self.merged {
            return m.clone();
        }
        match &self.versions {
            Some(v) => v.winner.and_then(|(w, _)| v.sources.get(w)).map(|s| s.text.lines().map(str::to_owned).collect()).unwrap_or_default(),
            None => Vec::new(),
        }
    }

    fn winner(&self) -> Option<usize> {
        self.versions.as_ref()?.winner.map(|(w, _)| w)
    }

    /// The right-hand pane is the merge draft, whichever version wins in game.
    fn editable_pane(&self) -> usize {
        self.versions.as_ref().map_or(0, |v| editable_version(v))
    }

    /// The text buffer behind one version pane.
    fn editor_mut(&mut self, n: usize) -> &mut text_editor::Content {
        if n == self.editable_pane() { &mut self.merge_editor } else { &mut self.source_editors[n] }
    }

    /// Scroll the other text panes by the same number of lines. Applying the
    /// action to their buffers doesn't produce another scroll action, so
    /// there is no echo to guard against.
    fn scroll_editors(&mut self, from: usize, lines: i32) {
        let panes = self.versions.as_ref().map_or(0, |v| v.sources.len());
        for n in (0..panes).filter(|&n| n != from) {
            self.editor_mut(n).perform(text_editor::Action::Scroll { lines });
        }
    }

    fn open_block_menu(&mut self, block: Block) -> Task<Message> {
        self.menu = Some((block, Point::ORIGIN));
        self.focus = Some(block);
        self.change = self.change_from_block(block);
        Task::none()
    }

    /// Cached diff/highlight data for one pane. The key includes the merge
    /// text and the current change, so an edit or a selection can't show
    /// stale blocks, and a redraw of a large file doesn't recompute hunks.
    fn pane_data_for(&self, n: usize) -> Arc<PaneData> {
        let (Some(v), Some(item)) = (self.versions.as_ref(), self.selected) else {
            return Arc::new(PaneData::default());
        };
        let key = PaneKey {
            item,
            version: n,
            merge: self.merge_lines().join("\n"),
            compare: self.compare,
            change: self.change,
        };
        if let Some(data) = self.panes.borrow().get(&key) {
            return data.clone();
        }
        let data = Arc::new(compute_pane_data(v, n, &key.merge, key.compare, key.change));
        let mut panes = self.panes.borrow_mut();
        // Bound the memory held for long editing sessions.
        if panes.len() >= 48 {
            panes.clear();
        }
        panes.insert(key, data.clone());
        data
    }

    /// Every block of the other versions that the merge lacks, in reading
    /// order (version by version). The editable pane holds the merge, so it
    /// has no blocks of its own to add.
    fn blocks(&self) -> Vec<Block> {
        let Some(v) = &self.versions else { return Vec::new() };
        let editable = self.editable_pane();
        (0..v.sources.len())
            .filter(|&n| n != editable)
            .flat_map(|n| {
                let mut seen = Vec::new();
                for block in self.pane_data_for(n).block.iter().flatten() {
                    if !seen.contains(block) {
                        seen.push(*block);
                    }
                }
                seen
            })
            .collect()
    }

    fn refocus(&mut self) {
        let blocks = self.blocks();
        self.focus = self.focus.and_then(|f| blocks.iter().copied().find(|b| *b == f).or_else(|| blocks.iter().copied().find(|b| b.version == f.version && b.hunk >= f.hunk)).or_else(|| blocks.last().copied()));
        let changes = self.changes();
        self.change = self
            .focus
            .and_then(|f| self.change_from_block(f))
            .or_else(|| self.change.filter(|c| changes.contains(c)));
    }

    /// The line diff between the merge and one version, ignoring spacing.
    fn version_diff(&self, version: usize) -> Diff {
        let Some(source) = self.versions.as_ref().and_then(|v| v.sources.get(version)) else {
            return Diff::default();
        };
        diff::lines(&self.merge_lines().join("\n"), &source.text, true)
    }

    /// Every changed hunk the other versions offer, in reading order.
    fn changes(&self) -> Vec<Change> {
        let Some(v) = &self.versions else { return Vec::new() };
        let editable = self.editable_pane();
        (0..v.sources.len())
            .filter(|&n| n != editable)
            .flat_map(|n| {
                let count = self.pane_data_for(n).diff.hunks.len();
                (0..count).map(move |hunk| Change { version: n, hunk })
            })
            .collect()
    }

    /// The diff hunk nearest the block the user pointed at.
    fn change_from_block(&self, block: Block) -> Option<Change> {
        let v = self.versions.as_ref()?;
        let source = v.sources.get(block.version)?;
        let merge = self.merge_lines();
        let theirs: Vec<&str> = source.text.lines().collect();
        let local = hunks(&theirs, &merge).get(block.hunk)?.clone();
        let d = self.version_diff(block.version);
        if d.hunks.is_empty() {
            return None;
        }
        let (hunk, _) = d.hunks.iter().enumerate().min_by_key(|(_, h)| {
            if h.right.start < local.dst.end && h.right.end > local.dst.start {
                0
            } else if h.right.end <= local.dst.start {
                local.dst.start - h.right.end
            } else {
                h.right.start - local.dst.end
            }
        })?;
        Some(Change { version: block.version, hunk })
    }

    /// The Add Above/Below/Replace block nearest the selected diff hunk.
    fn block_from_change(&self, change: Change) -> Option<Block> {
        let v = self.versions.as_ref()?;
        let source = v.sources.get(change.version)?;
        let merge = self.merge_lines();
        let theirs: Vec<&str> = source.text.lines().collect();
        let blocks = hunks(&theirs, &merge);
        let h = self.version_diff(change.version).hunks.get(change.hunk)?.clone();
        if blocks.is_empty() {
            return None;
        }
        let (hunk, _) = blocks.iter().enumerate().min_by_key(|(_, b)| {
            if b.dst.start < h.right.end && b.dst.end > h.right.start {
                0
            } else if b.dst.end <= h.right.start {
                h.right.start - b.dst.end
            } else {
                b.dst.start - h.right.end
            }
        })?;
        Some(Block { version: change.version, hunk })
    }

    fn apply(&mut self, op: Op, block: Block) {
        let Some(v) = &self.versions else { return };
        let source: Vec<&str> = v.sources[block.version].text.lines().collect();
        let merge = self.merge_lines();
        let Some(h) = hunks(&source, &merge).get(block.hunk).cloned() else { return };
        let theirs: Vec<String> = source[h.src.clone()].iter().map(|l| l.to_string()).collect();
        let mut next = merge.clone();
        match op {
            Op::Above => drop(next.splice(h.dst.start..h.dst.start, theirs)),
            Op::Below => drop(next.splice(h.dst.end..h.dst.end, theirs)),
            Op::Replace => drop(next.splice(h.dst.clone(), theirs)),
        }
        self.undo.push(self.merged.clone());
        self.merged = Some(next);
        self.refocus();
    }

    /// Sends the merge so far and another version to the configured tool.
    /// The result comes back to [`Message::MergeToolDone`] for review.
    fn merge_tool(&mut self, library: &Library) -> (Task<Message>, Notice) {
        let (Some(versions), Some(item)) = (self.versions.clone(), self.selected) else {
            return (Task::none(), None);
        };
        if self.tool_running {
            return (Task::none(), None);
        }
        let command = library.settings.merge_tool.trim().to_owned();
        if command.is_empty() {
            return (Task::none(), Some((t!("Choose a merge tool in Preferences → Merging first"), true)));
        }
        let tool = crate::external_tool::name(&command);
        let winner = versions.winner.map(|(w, _)| w);
        let Some(right) = (0..versions.sources.len())
            .find(|&n| Some(n) != winner)
            .or(winner)
            .and_then(|n| versions.sources.get(n))
        else {
            return (Task::none(), Some((t!("There is no second version to merge here"), true)));
        };
        let left_label = winner
            .and_then(|w| versions.sources.get(w))
            .map_or_else(|| t!("Your merge"), |s| s.label.clone());
        let request = crate::external_tool::Request {
            command,
            left_label,
            left_text: self.merge_lines().join("\n"),
            right_label: right.label.clone(),
            right_text: right.text.clone(),
            base: versions.vanilla.as_ref().map(|v| v.text.clone()),
        };
        self.tool_running = true;
        let task = crate::external_tool::run(request).map(move |result| Message::MergeToolDone(item, tool.clone(), result));
        (task, None)
    }

    /// Checks what the tool saved before it goes into the editor.
    fn validate_tool_result(&self, item: Item, text: &str) -> Result<String, String> {
        let (Some(a), Some(v)) = (&self.analysis, &self.versions) else {
            return Err(t!("Nothing to merge is open"));
        };
        match item {
            Item::Object(i) => {
                let c = a.report.objects.get(i).ok_or_else(|| t!("This conflict is no longer in the scan"))?;
                drukhal_core::merge_dialog::validate(&c.category, &c.key, text)
            }
            Item::File(i) => {
                let f = a.report.files.get(i).ok_or_else(|| t!("This conflict is no longer in the scan"))?;
                let checked = drukhal_core::merge::validate::validate_file(&f.path, text, v.vanilla.as_ref(), &v.sources, None);
                match checked.error_summary() {
                    Some(problems) => Err(problems),
                    None => Ok(checked.normalized),
                }
            }
        }
    }

    /// Works out every simple conflict's resolution off the UI thread; the
    /// app then saves them (see [`Message::SimpleReady`]).
    fn merge_simple(&mut self, library: &Library) -> Task<Message> {
        let Some(a) = self.analysis.clone() else { return Task::none() };
        if self.merging_simple {
            return Task::none();
        }
        let todo: Vec<usize> = self
            .queue
            .iter()
            .filter_map(|&item| match item {
                Item::Object(i) if a.simple.contains_key(&i) && !library.merged(&a.report.objects[i].category, &a.report.objects[i].key) => Some(i),
                _ => None,
            })
            .collect();
        if todo.is_empty() {
            return Task::none();
        }
        self.merging_simple = true;
        let game_dir = library.game_dir();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    todo.into_iter()
                        .filter_map(|i| {
                            let v = load_versions(&a, i, game_dir.clone());
                            let resolved = drukhal_core::merge::trivial::resolve(v.vanilla.as_ref(), &v.sources)?;
                            let c = &a.report.objects[i];
                            Some((c.category.clone(), c.key.clone(), v.sources[resolved.index].text.clone(), v.prints))
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default()
            },
            |resolved| Message::SimpleReady(Arc::new(resolved)),
        )
    }

    /// What a stale merge's sources hold now, from the last scan, for
    /// keeping it as it is.
    fn current_prints(&self, library: &Library, stale: &patch::Stale) -> Result<Vec<Print>, String> {
        let a = self.analysis.as_ref().ok_or_else(|| t!("Scan first, so the mods it comes from are known"))?;
        let source_mod = |m: usize| -> Option<patch::SourceMod> { Some((a.ids.get(m)?.clone(), a.names.get(m)?.clone(), a.roots.get(m)?.clone()?)) };
        let game_dir = library.game_dir();
        let prints = match &stale.object {
            Some((category, key)) => {
                let defs = a.report.objects.iter().find(|c| &c.category == category && &c.key == key).map(|c| c.definitions.iter().filter_map(|d| Some((source_mod(d.mod_position)?, d.file.clone()))).collect::<Vec<_>>()).unwrap_or_default();
                if defs.is_empty() && !(stale.content && !stale.untracked) {
                    return Err(t!("Its mods don't conflict over it any more. Remove it from the patch, or enable them and rescan."));
                }
                patch::object_prints(category, key, game_dir.as_deref(), &defs)
            }
            None => {
                let mods = a.report.files.iter().find(|f| f.path.eq_ignore_ascii_case(&stale.path)).map(|f| f.mods.iter().filter_map(|&m| source_mod(m)).collect::<Vec<_>>()).unwrap_or_default();
                if mods.is_empty() {
                    return Err(t!("Its mods don't conflict over it any more. Remove it from the patch, or enable them and rescan."));
                }
                patch::file_prints(&stale.path, game_dir.as_deref(), &mods)
            }
        };
        Ok(prints)
    }

    /// Asks the configured AI provider to merge the object, off the UI thread.
    fn merge_ai(&mut self, library: &Library) -> Task<Message> {
        let (Some(versions), Some(item), Some(a)) = (self.versions.clone(), self.selected, self.analysis.clone()) else { return Task::none() };
        if matches!(self.ai, Some(Ai::Running)) {
            return Task::none();
        }
        let run = self.ai_progress.run.wrapping_add(1);
        let cancel = ai::CancelToken::new();
        self.ai_progress = AiProgress { run, cancel: Some(cancel.clone()), ..AiProgress::default() };
        self.ai = Some(Ai::Running);
        let settings = library.settings.clone();
        let game_version = library.game_version().map(str::to_owned);
        // The blocking job sends each piece of reasoning down a plain
        // channel; the stream drains it onto the UI without blocking a frame.
        let (tx, rx) = std::sync::mpsc::channel::<ai::Progress>();
        Task::stream(iced::stream::channel(32, move |mut out: iced::futures::channel::mpsc::Sender<Message>| async move {
            let job = tokio::task::spawn_blocking(move || {
                // The key lives in the system keyring; reading it can block.
                let settings = settings.with_keyring().settings;
                let provider = settings.ready_provider().ok_or_else(|| t!("Set up an AI provider in the settings first"))?;
                ai::set_instructions(&settings.ai_instructions);
                let (category, key, path) = match item {
                    Item::Object(i) => (a.report.objects[i].category.clone(), a.report.objects[i].key.clone(), None),
                    Item::File(i) => {
                        let path = a.report.files[i].path.clone();
                        (drukhal_core::merge::file_merge::category(&path), path.rsplit('/').next().unwrap_or(&path).to_owned(), Some(path))
                    }
                };
                let ctx = ai::MergeContext {
                    is_fios: conflicts::is_fios(&category),
                    category,
                    key,
                    game_version,
                    winner: versions.winner.map(|(w, reason)| (versions.positions[w], versions.sources[w].label.clone(), reason)),
                    load_positions: versions.positions.clone(),
                    prints: versions.prints.clone(),
                    ..Default::default()
                };
                let checked = match &path {
                    Some(path) => ai::merge_file_checked_cancellable(&provider, &ctx, path, versions.vanilla.as_ref(), &versions.sources, None, Some(&cancel), &mut |p| {
                        let _ = tx.send(p);
                    })?,
                    None => ai::merge_checked_cancellable(&provider, &ctx, versions.vanilla.as_ref(), &versions.sources, None, Some(&cancel), &mut |p| {
                        let _ = tx.send(p);
                    })?,
                };
                // `Checked` keeps the model's last answer even when the
                // validator rejects it, so it can be reviewed and used.
                Ok(ai_draft(checked))
            });
            loop {
                match rx.try_recv() {
                    Ok(progress) => {
                        let _ = out.send(Message::AiStream(item, run, progress)).await;
                        continue;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
                }
                if job.is_finished() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            // Drain anything emitted just as the job ended.
            while let Ok(progress) = rx.try_recv() {
                let _ = out.send(Message::AiStream(item, run, progress)).await;
            }
            let result = job.await.unwrap_or_else(|_| Err(t!("The merge failed")));
            let _ = out.send(Message::AiDone(item, run, result)).await;
        }))
    }

    fn open_ignore(&mut self, library: &Library) {
        let (Some(a), Some(item)) = (&self.analysis, self.selected) else { return };
        let count = |test: &dyn Fn(Item) -> bool| self.queue.iter().filter(|&&i| test(i)).count();
        let scopes = match item {
            Item::Object(i) => {
                let c = &a.report.objects[i];
                let mods: Vec<&str> = mods_of_object(c).into_iter().map(|m| a.names[m].as_str()).collect();
                let same_mods = mods_of_object(c);
                vec![
                    (Scope::Key { key: scan::object_key(&c.category, &c.key), label: tf!("Only {key}", key = c.key.as_str()) }, 1, t!("Just this conflict.")),
                    (
                        Scope::Key { key: scan::objects_folder_key(&c.category), label: tf!("Everything in {folder}", folder = c.category.as_str()) },
                        count(&|it| matches!(it, Item::Object(k) if a.report.objects[k].category == c.category)),
                        t!("Every object conflict in this folder, now and after later scans."),
                    ),
                    (
                        Scope::Rule { rule: scan::mods_rule(&mods), label: tf!("Whenever {mods} conflict", mods = mods.join(" & ")) },
                        count(&|it| match it {
                            Item::Object(k) => mods_of_object(&a.report.objects[k]) == same_mods,
                            Item::File(k) => a.report.files[k].mods.iter().copied().collect::<BTreeSet<_>>() == same_mods,
                        }),
                        t!("Any conflict between exactly these mods, wherever it is. Saved as an ignore rule."),
                    ),
                ]
            }
            Item::File(i) => {
                let f = &a.report.files[i];
                let mods: Vec<&str> = f.mods.iter().map(|&m| a.names[m].as_str()).collect();
                let folder = scan::file_folder(&f.path).to_owned();
                vec![
                    (Scope::Key { key: scan::file_key(&f.path), label: tf!("Only {file}", file = f.path.as_str()) }, 1, t!("Just this file.")),
                    (
                        Scope::Key { key: scan::files_folder_key(&folder), label: tf!("Every file in {folder}", folder = folder.as_str()) },
                        count(&|it| matches!(it, Item::File(k) if scan::file_folder(&a.report.files[k].path).eq_ignore_ascii_case(&folder))),
                        t!("Every file override in this folder."),
                    ),
                    (Scope::Rule { rule: scan::mods_rule(&mods), label: tf!("Whenever {mods} conflict", mods = mods.join(" & ")) }, 0, t!("Any conflict between exactly these mods, wherever it is. Saved as an ignore rule.")),
                ]
            }
        };
        let _ = library;
        self.ignore = Some(IgnoreSheet { scopes, picked: 0 });
    }

    /// The folder and the scanned position of the mod whose version the
    /// selected conflict's game uses, for a `won by` rule.
    fn folder_and_winner(&self) -> Option<(String, usize)> {
        let a = self.analysis.as_deref()?;
        let folder_and_position = match self.selected? {
            Item::Object(i) => {
                let c = &a.report.objects[i];
                let winner = c.winner()?;
                (c.category.clone(), c.definitions[winner.0].mod_position)
            }
            Item::File(i) => {
                let f = &a.report.files[i];
                (scan::file_folder(&f.path).to_owned(), *f.mods.last()?)
            }
        };
        (a.names.get(folder_and_position.1).is_some() && !folder_and_position.0.is_empty()).then_some(folder_and_position)
    }

    pub fn header_actions<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let when = match (&self.analysis, self.scanning) {
            (_, true) => t!("Scanning…"),
            (Some(a), false) => tf!("Scanned in {seconds} s", seconds = format!("{:.1}", a.seconds)),
            (None, false) => String::new(),
        };
        row![
            text(when).size(13).color(c(p.muted)),
            button(text(if self.merging_simple { t!("Merging…") } else { t!("Merge simple ones") }).size(14))
                .padding([10, 18])
                .on_press_maybe((!self.scanning && !self.merging_simple && self.analysis.as_ref().is_some_and(|a| !a.simple.is_empty())).then_some(Message::MergeSimple))
                .style(move |_, s| pill(p.secondary, p.on_window, s)),
            button(row![icon(icons::REFRESH, 16, p.on_window), text(t!("Rescan")).size(14)].spacing(8).align_y(iced::Center)).padding([10, 18]).on_press_maybe((!self.scanning).then_some(Message::Scan)).style(move |_, s| pill(p.container_high, p.on_window, s)),
            button(row![icon(icons::HIDE, 16, p.on_window), text(t!("Rules…")).size(14)].spacing(8).align_y(iced::Center)).padding([10, 18]).on_press_maybe(self.analysis.is_some().then_some(Message::OpenRules)).style(move |_, s| pill(p.container_high, p.on_window, s)),
        ]
        .spacing(12)
        .align_y(iced::Center)
        .into()
    }

    pub fn status_line(&self, library: &Library) -> String {
        match &self.analysis {
            Some(a) => {
                let done = self.queue.iter().filter(|&&i| self.status(library, i) == Status::Done).count();
                let hidden = a.report.objects.len() + a.report.files.len() - self.queue.len();
                tf!("{count} conflicts between {mods} mods · {done} done · {hidden} ignored", count = self.queue.len(), mods = a.names.len(), done = done, hidden = hidden)
            }
            None => String::new(),
        }
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let main: Element<'a, Message> = match (self.view, &self.analysis) {
            (View::Behind, _) => self.behind.view(library, p).map(Message::Behind),
            (View::Order, _) => self.order.view(library, p).map(Message::Order),
            (View::Script, _) => self.script.view(library, p).map(Message::Script),
            (_, None) => placeholder(p, if self.scanning { t!("Scanning your mods…") } else { t!("Not scanned yet") }, if self.scanning { t!("Reading every enabled mod's files. A big load order takes a minute the first time; later scans only read what changed.") } else { t!("Scan the load order to find where mods overwrite each other.") }),
            (View::Ignored, Some(_)) => self.ignored(library, p),
            (View::Patches, Some(_)) => self.patches(library, p),
            (View::Lookup, Some(a)) => self.lookup_view(p, a),
            (View::Queue, Some(a)) => row![self.queue_pane(library, p, a), self.detail(library, p, a)].spacing(12).into(),
        };
        row![self.rail(p), main].spacing(12).height(Fill).into()
    }

    /// What the app draws over everything: the context menu, the ignore
    /// sheet, or a tool's own sheet.
    pub fn overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        self.ignore_rules
            .overlay(p)
            .map(|element| element.map(Message::IgnoreRules))
            .or_else(|| self.ignore_sheet(p))
            .or_else(|| self.menu(p))
            .or_else(|| self.behind.overlay(p).map(|element| element.map(Message::Behind)))
            .or_else(|| self.script.overlay(p).map(|element| element.map(Message::Script)))
    }

    pub fn place_menu(&mut self, at: Point) {
        if let Some((_, place)) = &mut self.menu {
            *place = at;
        }
    }

    fn rail<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let item = |v: View, label: String, glyph: &'static [u8]| {
            let selected = v == self.view;
            let fg = if selected { p.on_window } else { p.muted };
            column![
                button(container(icon(glyph, 20, fg)).center_x(Fill)).width(52).padding([6, 0]).on_press(Message::View(v)).style(move |_, s| if selected { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) }),
                text(label).size(11).color(c(fg)),
            ]
            .spacing(4)
            .align_x(iced::Center)
        };
        container(column![
            item(View::Queue, t!("Queue"), icons::WARNING),
            item(View::Lookup, t!("Look up"), icons::SEARCH),
            item(View::Patches, t!("Patch"), icons::PATCH),
            item(View::Ignored, t!("Ignored"), icons::HIDE),
            item(View::Behind, t!("Game update"), icons::GAMES),
            item(View::Order, t!("Load order"), icons::LIST),
            item(View::Script, t!("Scripts"), icons::INFO),
        ]
        .spacing(10)
        .align_x(iced::Center))
        .width(76)
        .height(Fill)
        .padding([14, 8])
        .style(move |_| surface(p.container_low, p.on_window, 24.0))
        .into()
    }

    fn queue_pane<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis) -> Element<'a, Message> {
        let total = self.queue.len();
        let done = self.queue.iter().filter(|&&i| self.status(library, i) == Status::Done).count();
        let progress = {
            let w = 300.0 * done as f32 / total.max(1) as f32;
            row![container(space()).width(w).height(8).style(move |_| surface(p.success, p.success, 4.0)), container(space()).width(Fill).height(8).style(move |_| surface(p.container_high, p.container_high, 4.0))].spacing(2)
        };
        let filters = row(Filter::ALL.iter().map(|&f| {
            let on = f == self.filter;
            button(text(f.label()).size(12))
                .padding([5, 10])
                .on_press(Message::Filter(f))
                .style(move |_, s| {
                    let mut st = if on { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) };
                    if !on {
                        st.border = Border { radius: 999.0.into(), width: 1.0, color: alpha(p.outline, 0.5) };
                    }
                    st
                })
                .into()
        }))
        .spacing(4)
        .wrap();
        let shown = self.shown(library);
        let split = shown.partition_point(|&item| self.status(library, item) != Status::Done);
        let (open, done_items) = shown.split_at(split);
        let more = open.len().saturating_sub(QUEUE_LIMIT);
        let mut list = column(open.iter().copied().take(QUEUE_LIMIT).map(|i| self.queue_row(library, p, a, i))).spacing(4);
        if more > 0 {
            list = list.push(container(text(tnf!("{count} more; search to narrow them", "{count} more; search to narrow them", count = more)).size(12).color(c(p.muted))).padding(10));
        }
        if !done_items.is_empty() {
            let done_more = done_items.len().saturating_sub(QUEUE_LIMIT);
            let rows = column(done_items.iter().copied().take(QUEUE_LIMIT).map(|i| self.queue_row(library, p, a, i))).spacing(4);
            // The Done filter asks for these; elsewhere they stay folded away
            // at the bottom until opened.
            if self.filter != Filter::Done {
                list = list.push(self.done_header(p, done_items.len(), self.done_open));
                if self.done_open {
                    list = list.push(rows);
                }
            } else {
                list = list.push(rows);
            }
            if self.done_expanded() && done_more > 0 {
                list = list.push(container(text(tnf!("{count} more; search to narrow them", "{count} more; search to narrow them", count = done_more)).size(12).color(c(p.muted))).padding(10));
            }
        }
        let mut errors: Element<'a, Message> = space().into();
        if !a.report.errors.is_empty() || !a.report.skipped.is_empty() {
            errors = text(tf!("{files} files couldn't be read, {mods} mods were skipped", files = a.report.errors.len(), mods = a.report.skipped.len())).size(11).color(c(p.warning)).into();
        }
        container(
            column![
                row![text(tnf!("{count} conflict", "{count} conflicts", count = total)).size(20), space().width(Fill), text(tnf!("{count} mod", "{count} mods", count = a.names.len())).size(12).color(c(p.muted))].align_y(iced::Center),
                progress,
                text(tf!("{done} done · {left} to go", done = done, left = total - done)).size(11).color(c(p.muted)),
                errors,
                text_input(&t!("Search objects and files"), &self.search).on_input(Message::Search).padding([8, 14]).style(move |_, _| field(p, 999.0, false)),
                filters,
                scrollable(list).height(Fill),
            ]
            .spacing(10),
        )
        .width(360)
        .height(Fill)
        .padding(14)
        .style(move |_| surface(p.container_low, p.on_window, 24.0))
        .into()
    }

    fn done_header<'a>(&self, p: &'a Palette, count: usize, open: bool) -> Element<'a, Message> {
        let glyph = if open { icons::DOWN_ARROW } else { icons::NEXT };
        button(
            row![
                icon(glyph, 14, p.muted),
                text(tf!("Done · {count}", count = count)).size(13).color(c(p.muted)),
                space().width(Fill),
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .width(Fill)
        .padding([8, 12])
        .on_press(Message::ToggleDone)
        .style(move |_, s| ghost(p.on_window, s))
        .into()
    }

    fn queue_row<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis, item: Item) -> Element<'a, Message> {
        let selected = self.selected == Some(item);
        let status = self.status(library, item);
        let (label, tone) = status_look(p, status);
        let edited = selected && self.merged.is_some();
        let (title, subtitle) = match item {
            Item::Object(i) => {
                let cf = &a.report.objects[i];
                let mods = mods_of_object(cf).into_iter().map(|m| initials(&a.names[m])).collect::<Vec<_>>().join(" · ");
                (cf.key.clone(), format!("{} · {mods}", cf.category))
            }
            Item::File(i) => {
                let f = &a.report.files[i];
                let mods = f.mods.iter().map(|&m| initials(&a.names[m])).collect::<Vec<_>>().join(" · ");
                (f.path.rsplit('/').next().unwrap_or(&f.path).to_owned(), format!("{} · {mods}", scan::file_folder(&f.path)))
            }
        };
        let content = row![
            container(space()).width(4).height(40).style(move |_| surface(tone, tone, 2.0)),
            column![text(title).font(MONO).size(13).wrapping(text::Wrapping::Glyph), text(subtitle).size(11).color(c(p.muted)).wrapping(text::Wrapping::Glyph)].spacing(4).width(Fill),
            if edited { chip(t!("Editing"), p.accent) } else { chip(label, tone) },
        ]
        .spacing(12)
        .align_y(iced::Center);
        button(content)
            .width(Fill)
            .padding([10, 12])
            .on_press(Message::Select(item))
            .style(move |_, s| {
                let mut st = if selected { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) };
                st.border.radius = 16.0.into();
                st
            })
            .into()
    }

    fn detail<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis) -> Element<'a, Message> {
        match self.selected {
            None => placeholder(p, t!("Nothing left to resolve"), t!("Every conflict here is merged or ignored.")),
            Some(Item::File(i)) if !drukhal_core::merge::file_merge::mergeable(&a.report.files[i].path) => self.file_detail(library, p, a, &a.report.files[i]),
            Some(item) => self.object_detail(library, p, a, item),
        }
    }

    fn file_detail<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis, f: &'a FileConflict) -> Element<'a, Message> {
        let last = f.mods.last().copied();
        let rows = column(f.mods.iter().map(|&m| {
            let wins = Some(m) == last;
            let badge: Element<'a, Message> = if wins { filled_chip(t!("In game"), p.accent, p.on_accent) } else { space().into() };
            container(
                row![
                    text(format!("#{}", m + 1)).font(MONO).size(12).color(c(p.muted)),
                    text(a.names[m].as_str()).size(15).width(Fill),
                    badge,
                    button(text(tf!("Keep {name}'s", name = short(&a.names[m]))).size(13)).padding([8, 14]).on_press_maybe(a.roots[m].is_some().then_some(Message::KeepFile(m))).style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(12)
                .align_y(iced::Center),
            )
            .padding([12, 16])
            .style(move |_| container::Style { border: Border { radius: 16.0.into(), width: if wins { 2.0 } else { 0.0 }, color: c(p.accent) }, ..surface(p.container, p.on_window, 16.0) })
            .into()
        }))
        .spacing(8);
        let done = library.merged_file(&f.path);
        column![
            column![text(scan::file_folder(&f.path).to_owned()).size(12).color(c(p.accent)), text(f.path.rsplit('/').next().unwrap_or(&f.path).to_owned()).font(MONO).size(24)].spacing(2).padding([0, 8]),
            banner(p, if done { t!("The merged patch ships its own copy of this file.") } else { t!("Several mods ship this file; the game loads only the copy from the mod that loads last. Keeping one copies it into the merged patch.") }),
            scrollable(rows).height(Fill),
            container(row![space().width(Fill), button(row![icon(icons::HIDE, 16, p.muted), text(t!("Ignore…")).size(13).color(c(p.muted))].spacing(6).align_y(iced::Center)).padding([10, 14]).on_press(Message::OpenIgnore).style(move |_, s| ghost(p.on_window, s))]).padding(14).width(Fill).style(move |_| surface(p.container_high, p.on_window, 24.0)),
        ]
        .spacing(12)
        .width(Fill)
        .into()
    }

    /// Opens the merge tool chosen in Preferences on two of these versions.
    fn merge_tool_button<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let label = if self.tool_running { t!("Waiting for merge tool…") } else { t!("Merge Tool…") };
        button(row![icon(icons::TOOLS, 16, p.on_window), text(label).size(13)].spacing(6).align_y(iced::Center))
            .padding([10, 14])
            .on_press_maybe((!self.tool_running && self.versions.is_some()).then_some(Message::MergeTool))
            .style(move |_, s| pill(p.container, p.on_window, s))
            .into()
    }

    /// An object's, or a text file's, versions and the merge being built.
    /// The collapsible reasoning panel. Collapsed it previews the latest
    /// thought; expanded it follows the stream as it arrives.
    fn reasoning_pane<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let progress = &self.ai_progress;
        if self.ai.is_none() && progress.thinking.is_empty() && progress.output.is_empty() {
            return None;
        }
        let running = matches!(self.ai, Some(Ai::Running));
        let latest = progress.latest();
        let title = if running {
            if progress.thinking.is_empty() { t!("Waiting for the model…") } else { tf!("Thinking: {thought}", thought = latest.as_str()) }
        } else if progress.output.is_empty() {
            tnf!("Reasoning ({count} word)", "Reasoning ({count} words)", count = progress.words())
        } else {
            t!("AI merge finished")
        };
        let caret = if progress.expanded { icons::DOWN_ARROW } else { icons::NEXT };
        let mut head = row![
            button(row![icon(caret, 14, p.muted), text(title).size(12).width(Fill)].spacing(8).align_y(iced::Center)).padding([8, 10]).on_press(Message::ToggleAiReasoning).style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        if running {
            head = head.push(button(text(t!("Stop")).size(12)).padding([6, 12]).on_press(Message::AiStop).style(move |_, s| pill(p.warning, p.on_window, s)));
        }
        let mut body = column![head].spacing(6);
        if progress.expanded {
            let mut view = column![text(progress.thinking.as_str()).size(12).color(c(p.muted))].spacing(8);
            if !progress.output.is_empty() {
                view = view.push(column![text(t!("The model's answer")).size(12), text(progress.output.as_str()).size(12).font(MONO)].spacing(4));
            }
            body = body.push(container(
                scrollable(view)
                    .id(reasoning_id())
                    .direction(scrollable::Direction::Both { vertical: scrollable::Scrollbar::default(), horizontal: scrollable::Scrollbar::default() })
                    .height(180)
                    .width(Fill),
            )
            .padding([8, 10])
            .width(Fill)
            .style(move |_| surface(p.window, p.on_window, 12.0)));
        } else if running && progress.thinking.is_empty() {
            body = body.push(text(t!("What the model is thinking will appear here.")).size(11).color(c(p.muted)));
        }
        Some(container(body).padding([8, 12]).width(Fill).style(move |_| surface(p.container_low, p.on_window, 16.0)).into())
    }

    fn object_detail<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis, item: Item) -> Element<'a, Message> {
        let (place, title) = match item {
            Item::Object(i) => (a.report.objects[i].category.clone(), a.report.objects[i].key.clone()),
            Item::File(i) => {
                let path = &a.report.files[i].path;
                (scan::file_folder(path).to_owned(), path.rsplit('/').next().unwrap_or(path).to_owned())
            }
        };
        let category = match item {
            Item::Object(i) => a.report.objects[i].category.clone(),
            Item::File(i) => drukhal_core::merge::file_merge::category(&a.report.files[i].path),
        };
        let step = |label: String, glyph: &'static [u8], by: isize| {
            button(row![icon(glyph, 16, p.on_window), text(label).size(13)].spacing(6).align_y(iced::Center)).padding([8, 14]).on_press(Message::Step(by)).style(move |_, s| pill(p.container_high, p.on_window, s))
        };
        let has_vanilla = self.versions.as_ref().is_some_and(|v| v.vanilla.is_some());
        let segment = |label: String, mode: Compare| {
            let on = self.compare == mode;
            let enabled = mode == Compare::Merge || has_vanilla;
            button(text(label).size(12).color(c(if enabled { if on { p.on_window } else { p.muted } } else { p.outline })))
                .padding([6, 12])
                .on_press_maybe(enabled.then_some(Message::Compare(mode)))
                .style(move |_, s| if on { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
        };
        let compare = container(row![text(t!("Compare with")).size(12).color(c(p.muted)), segment(t!("the merge"), Compare::Merge), segment(t!("the base game"), Compare::Base)].spacing(4).align_y(iced::Center))
            .padding([2, 4])
            .style(move |_| container::Style { border: Border { radius: 999.0.into(), width: 1.0, color: alpha(p.outline, 0.5) }, ..Default::default() });
        let head = row![
            column![text(place).size(12).color(c(p.accent)), text(title).font(MONO).size(24)].spacing(2).width(Fill),
            compare,
            step(t!("Previous"), icons::PREVIOUS, -1),
            step(t!("Next"), icons::NEXT, 1),
        ]
        .spacing(8)
        .align_y(iced::Center)
        .padding([0, 8]);
        let Some(v) = &self.versions else {
            return column![head, placeholder(p, t!("Reading the versions…"), String::new())].spacing(12).width(Fill).into();
        };
        let merged = match item {
            Item::Object(i) => library.merged(&a.report.objects[i].category, &a.report.objects[i].key),
            Item::File(i) => library.merged_file(&a.report.files[i].path),
        };
        let winner_name = self.winner().map(|w| v.sources[w].label.clone()).unwrap_or_default();
        let why = match (&self.ai, self.compare, self.merged.is_some()) {
            (Some(Ai::Running), _, _) => t!("Merging with AI…"),
            (Some(Ai::Rejected { .. } | Ai::Overridden { .. }), _, _) => String::new(),
            (Some(Ai::Failed(e)), _, _) => e.clone(),
            (Some(Ai::Notes(notes)), _, _) => tf!("AI merge: {notes} Review it, then save.", notes = notes.as_str()),
            (None, Compare::Base, _) => t!("Coloured lines are what each mod changed from the base game; green where every mod made the same change. A bar at the left marks what you can still add to the merge."),
            (None, _, true) => tf!("You're building a merge on {name}'s version, the one the game uses. Right-click a highlighted block in another version, or use [ ] and A B R.", name = winner_name.as_str()),
            (None, _, false) if merged => t!("The merged patch has a merge of this object. Saving again replaces it."),
            (None, _, false) => match (item, v.winner) {
                (Item::Object(i), _) if a.simple.contains_key(&i) => tf!("{reason}. In game now: {name}'s version.", reason = a.simple[&i].as_str(), name = winner_name.as_str()),
                (Item::File(_), _) => tf!("Several mods ship this file; the game loads {name}'s copy, from the mod that loads last. Build a merge of them, or keep one.", name = winner_name.as_str()),
                (Item::Object(_), Some((_, reason))) => tf!("In game now: {name}'s version, because {reason}.", name = winner_name.as_str(), reason = reason.explain(conflicts::is_fios(&category))),
                (Item::Object(_), None) => String::new(),
            },
        };
        let warning = match &self.ai {
            Some(Ai::Rejected { problem, .. }) => Some(tf!("The AI's merge didn't pass the checks: {problem}. Its draft is kept; fix it by hand, use it anyway, or discard it.", problem = problem.as_str())),
            Some(Ai::Overridden { problem }) => Some(tf!("You chose to use a result that failed validation: {problem}. Check it before saving.", problem = problem.as_str())),
            _ => None,
        };
        let mut panes = row![].spacing(12).height(Fill);
        let has_base = self.compare == Compare::Base && v.vanilla.is_some();
        if let Some(vanilla) = &v.vanilla
            && has_base
        {
            panes = panes.push(base_pane(p, vanilla, library.game_version(), 0));
        }
        let merge = self.merge_lines();
        for n in 0..v.sources.len() {
            // Every pane is a TextEditor now: the right one holds the live
            // merge draft, the others show their version read-only. All of
            // them use the cached diff for the bar and line highlighting.
            let data = self.pane_data_for(n);
            panes = panes.push(self.code_pane(p, v, n, &merge, n + usize::from(has_base), data));
        }
        if v.sources.is_empty() {
            panes = panes.push(placeholder(p, t!("No version could be read"), tf!("Missing: {mods}", mods = v.missing.join(", "))));
        }
        let ai_ready = library.settings.ready_provider().is_some() || library.settings.key_in_keyring;
        let rule = self.folder_and_winner().map(|(folder, position)| Message::OpenRuleBuilder { folder: Some(folder), position: Some(position) });
        let rule_button = |p: &'a Palette| -> Element<'a, Message> {
            button(row![icon(icons::HIDE, 16, p.muted), text(t!("Add Rule…")).size(13).color(c(p.muted))].spacing(6).align_y(iced::Center))
                .padding([10, 14])
                .on_press_maybe(rule.clone())
                .style(move |_, s| ghost(p.on_window, s))
                .into()
        };
        let mut actions = if self.merged.is_some() {
            row![
                button(row![icon(icons::OK, 18, p.on_accent), text(t!("Save merge")).size(14).color(c(p.on_accent))].spacing(8).align_y(iced::Center)).padding([10, 18]).on_press(Message::SaveMerge).style(move |_, s| pill(p.accent, p.on_accent, s)),
                text(tf!("{count} lines · Ctrl+S", count = merge.len())).size(12).color(c(p.muted)),
                space().width(Fill),
                self.merge_tool_button(p),
                button(text(t!("Undo")).size(13)).padding([10, 16]).on_press_maybe((!self.undo.is_empty()).then_some(Message::Undo)).style(move |_, s| pill(p.container, p.on_window, s)),
                button(text(t!("Start over")).size(13).color(c(p.muted))).padding([10, 14]).on_press(Message::Reset).style(move |_, s| ghost(p.on_window, s)),
                rule_button(p),
            ]
        } else {
            let mut keep = row![].spacing(8);
            for (n, s) in v.sources.iter().enumerate() {
                keep = keep.push(button(text(tf!("Keep {name}", name = short(&s.label))).size(13)).padding([10, 16]).on_press(Message::Keep(n)).style(move |_, st| pill(p.container, p.on_window, st)));
            }
            let running = matches!(self.ai, Some(Ai::Running));
            row![
                button(row![icon(icons::AI, 18, p.on_accent), text(if running { t!("Merging…") } else { t!("Merge with AI") }).size(14).color(c(p.on_accent))].spacing(8).align_y(iced::Center))
                    .padding([10, 18])
                    .on_press_maybe((!running && ai_ready && v.sources.len() + usize::from(v.vanilla.is_some()) >= 2).then_some(Message::MergeAi))
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
                {
                    let stop: Element<'a, Message> = if running {
                        button(text(t!("Stop")).size(13)).padding([10, 16]).on_press(Message::AiStop).style(move |_, s| pill(p.warning, p.on_window, s)).into()
                    } else {
                        space().into()
                    };
                    stop
                },
                text(if ai_ready { String::new() } else { t!("Set up AI in the settings") }).size(12).color(c(p.muted)),
                space().width(Fill),
                keep,
                self.merge_tool_button(p),
                button(row![icon(icons::HIDE, 16, p.muted), text(t!("Ignore…")).size(13).color(c(p.muted))].spacing(6).align_y(iced::Center)).padding([10, 14]).on_press(Message::OpenIgnore).style(move |_, s| ghost(p.on_window, s)),
                rule_button(p),
            ]
        };
        if matches!(self.ai, Some(Ai::Rejected { .. })) {
            actions = actions
                .push(button(text(t!("Use It Anyway")).size(13)).padding([10, 16]).on_press(Message::UseAiAnyway).style(move |_, s| pill(p.warning, p.on_window, s)))
                .push(button(text(t!("Edit by hand")).size(13)).padding([10, 16]).on_press(Message::EditByHand).style(move |_, s| pill(p.container, p.on_window, s)))
                .push(button(text(t!("Discard")).size(13).color(c(p.muted))).padding([10, 14]).on_press(Message::DiscardAiDraft).style(move |_, s| ghost(p.on_window, s)));
        }
        let actions = container(actions.spacing(10).align_y(iced::Center)).padding(14).width(Fill).style(move |_| surface(p.container_high, p.on_window, 24.0));
        let mut banners = if warning.is_some() && why.is_empty() { column![] } else { column![banner(p, why)] };
        if let Some(message) = warning {
            banners = banners.push(warning_banner(p, message));
        }
        if let Some(reasoning) = self.reasoning_pane(p) {
            banners = banners.push(reasoning);
        }
        column![head, banners, panes, actions].spacing(12).width(Fill).into()
    }

    /// A compact diff bar above a version's lines: where its changed hunks
    /// are, and Take Change for the selected one.
    fn change_bar<'a>(&'a self, p: &'a Palette, v: &'a Versions, n: usize, merge: &[String], data: &PaneData) -> Option<Element<'a, Message>> {
        if n == self.editable_pane() {
            return None;
        }
        let d = &data.diff;
        let total = d.hunks.len();
        if total == 0 {
            return None;
        }
        let at = self.change.filter(|c| c.version == n).map(|c| c.hunk);
        let count = match at {
            Some(i) if i < total => tf!("Difference {number} of {total}", number = i + 1, total = total),
            _ => tnf!("{count} difference", "{count} differences", count = total),
        };
        let nav = |glyph: &'static [u8], by: isize| {
            button(icon(glyph, 14, p.on_window)).padding([4, 8]).on_press(Message::StepChange(by)).style(move |_, s| ghost(p.on_window, s))
        };
        let bar = row![
            nav(icons::UP, -1),
            nav(icons::DOWN_ARROW, 1),
            text(count).size(12).color(c(p.muted)),
            button(text(t!("Take change")).size(12)).padding([5, 10]).on_press_maybe(at.is_some().then_some(Message::TakeChange)).style(move |_, s| pill(p.container_high, p.on_window, s)),
        ]
        .spacing(6)
        .align_y(iced::Center);
        let mut body = column![bar];
        // The changed lines themselves, in a small reviewable preview.
        if let (Some(i), Some(source)) = (at, v.sources.get(n))
            && let Some(h) = d.hunks.get(i)
        {
            let mut rows = column![].spacing(2);
            let mut preview = false;
            let from = merge.iter().skip(h.left.start).take(h.left.end.saturating_sub(h.left.start)).take(6);
            for line in from {
                rows = rows.push(text(format!("− {line}")).font(MONO).size(11).color(c(p.error)));
                preview = true;
            }
            let to = source.text.lines().skip(h.right.start).take(h.right.end.saturating_sub(h.right.start)).take(6);
            for line in to {
                rows = rows.push(text(format!("+ {line}")).font(MONO).size(11).color(c(p.success)));
                preview = true;
            }
            if preview {
                body = body.push(container(rows).padding([6, 10]).width(Fill).style(move |_| surface(p.window, p.on_window, 10.0)));
            }
        }
        Some(container(body.spacing(4)).padding([6, 8]).width(Fill).style(move |_| surface(p.container, p.on_window, 12.0)).into())
    }

    /// One version. Both panes are `TextEditor`s, so either can select and
    /// copy text with the mouse and Ctrl+C. The right one is the live merge
    /// draft; the others have their editing actions dropped. Cached diff
    /// data drives the bar above the pane and colours the changed lines.
    fn code_pane<'a>(&'a self, p: &'a Palette, v: &'a Versions, n: usize, merge: &[String], pane: usize, data: Arc<PaneData>) -> Element<'a, Message> {
        let source = &v.sources[n];
        let wins = Some(n) == self.winner();
        let editable = n == self.editable_pane();
        let base_mode = self.compare == Compare::Base && v.vanilla.is_some();
        let edited = self.merged.is_some();
        let badge: Element<'a, Message> = if editable {
            filled_chip(t!("Editing"), p.accent, p.on_accent)
        } else if wins && edited {
            filled_chip(t!("In game · your merge"), p.accent, p.on_accent)
        } else if wins {
            filled_chip(t!("In game"), p.accent, p.on_accent)
        } else {
            text(t!("right-click a block")).size(11).color(c(p.muted)).into()
        };
        let keys: Element<'a, Message> = if editable {
            text(t!("Type to edit the merge · select and copy from the left")).size(11).color(c(p.muted)).into()
        } else if wins {
            space().into()
        } else {
            text(t!("[ ]  blocks   A above   B below   R replace   T take change")).font(MONO).size(11).color(c(p.muted)).into()
        };
        let mut body = column![
            row![
                container(text(format!("#{}", v.positions[n] + 1)).size(11).color(c(p.muted))).padding([5, 8]).style(move |_| surface(p.container_high, p.muted, 999.0)),
                column![text(source.label.as_str()).size(15), text(source.file.as_str()).font(MONO).size(11).color(c(p.muted))].spacing(2).width(Fill),
                badge,
            ]
            .spacing(10)
            .align_y(iced::Center),
        ];
        if let Some(bar) = self.change_bar(p, v, n, merge, &data) {
            body = body.push(bar);
        }
        let colors = line_tints(&data, base_mode).into_iter().map(|tint| tint.color(p)).collect();
        let editor = text_editor(if editable { &self.merge_editor } else { &self.source_editors[n] })
            .id(pane_id(pane))
            .on_action(move |action| if editable { Message::MergeAction(action) } else { Message::PaneAction(n, action) })
            .font(MONO)
            .size(12.5)
            .wrapping(text::Wrapping::None)
            .padding(10)
            .height(Fill)
            .style(move |_, _| text_editor::Style {
                background: Background::Color(c(p.window)),
                border: Border { radius: 12.0.into(), width: 1.0, color: alpha(p.outline, 0.4) },
                placeholder: c(p.muted),
                value: c(p.on_window),
                selection: c(p.secondary),
            })
            .highlight_with::<PaneHighlighter>(PaneHighlight { colors }, pane_highlight_format);
        // The read-only pane still needs a right-click menu: a MouseArea
        // forwards left clicks and drags to the TextEditor for selection.
        let area: Element<'a, Message> = if editable {
            editor.into()
        } else {
            mouse_area(editor).on_right_press(Message::OpenMenuAt(n)).into()
        };
        body = body.push(container(area).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 12.0)));
        body = body.push(keys);
        container(body.spacing(10))
        .padding(16)
        .width(Length::FillPortion(2))
        .height(Fill)
        .style(move |_| container::Style { border: Border { radius: 20.0.into(), width: if wins { 2.0 } else { 0.0 }, color: c(p.accent) }, ..surface(p.container, p.on_window, 20.0) })
        .into()
    }

    fn menu<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let (block, at) = self.menu?;
        let v = self.versions.as_ref()?;
        let source: Vec<&str> = v.sources[block.version].text.lines().collect();
        let merge = self.merge_lines();
        let h = hunks(&source, &merge).get(block.hunk)?.clone();
        let into = short(&v.sources[self.winner()?].label);
        let what = tnf!("{count} line", "{count} lines", count = h.src.len());
        let lines = |r: &Range<usize>| if r.len() == 1 { tf!("line {n}", n = r.start + 1) } else { tf!("lines {from}–{to}", from = r.start + 1, to = r.end) };
        let (above, below) = if h.dst.is_empty() {
            (tf!("Before line {n}", n = h.dst.start + 1), tf!("Before line {n}", n = h.dst.start + 1))
        } else {
            (tf!("Before line {n}", n = h.dst.start + 1), tf!("After line {n}", n = h.dst.end))
        };
        let item = |glyph: &'static [u8], label: String, key: &'static str, hint: String, msg: Message| {
            button(row![icon(glyph, 18, p.on_window), text(label).size(14).width(Fill), text(hint).size(12).color(c(p.muted)), text(key).size(11).font(MONO).color(c(p.muted)).width(14)].spacing(12).align_y(iced::Center))
                .width(Fill)
                .padding([9, 12])
                .on_press(msg)
                .style(move |_, s| {
                    let mut st = ghost(p.on_window, s);
                    st.border.radius = 10.0.into();
                    st
                })
        };
        let mut items = column![
            container(text(tf!("{what} from {from} into {into}'s version", what = what, from = short(&v.sources[block.version].label), into = into)).size(12).color(c(p.muted))).padding([6, 12]),
            item(icons::OK, t!("Take change"), "T", t!("Copy this difference into the merge"), Message::TakeChange),
            item(icons::UP, t!("Add above"), "A", above, Message::Apply(Op::Above, block)),
            item(icons::DOWN_ARROW, t!("Add below"), "B", below, Message::Apply(Op::Below, block)),
        ]
        .spacing(2);
        if !h.dst.is_empty() {
            items = items.push(item(icons::SWAP, t!("Replace"), "R", tf!("{lines} of the merge", lines = lines(&h.dst)), Message::Apply(Op::Replace, block)));
        }
        let card = container(items).padding(6).width(380).style(move |_| container::Style {
            shadow: Shadow { color: Color::from_rgba(0.0, 0.0, 0.0, 0.35), offset: Vector::new(0.0, 8.0), blur_radius: 24.0 },
            ..surface(p.container_high, p.on_window, 16.0)
        });
        let away = mouse_area(container(space()).width(Fill).height(Fill)).on_press(Message::CloseMenu).on_right_press(Message::CloseMenu);
        Some(stack![away, pin(card).x(at.x).y(at.y).width(Fill).height(Fill)].into())
    }

    fn ignore_sheet<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.ignore.as_ref()?;
        let options = column(sheet.scopes.iter().enumerate().map(|(i, (scope, hides, detail))| {
            let picked = i == sheet.picked;
            let dot = container(if picked { Element::from(container(space()).width(10).height(10).style(move |_| surface(p.accent, p.accent, 5.0))) } else { space().into() })
                .center(20)
                .style(move |_| container::Style { border: Border { radius: 10.0.into(), width: 2.0, color: c(if picked { p.accent } else { p.outline }) }, ..Default::default() });
            let count: Element<'a, Message> = if *hides > 0 { chip(tnf!("hides {count}", "hides {count}", count = *hides), if picked { p.accent } else { p.muted }) } else { space().into() };
            button(row![dot, column![text(scope.label()).size(14), text(detail.as_str()).size(12).color(c(p.muted))].spacing(2).width(Fill), count].spacing(14).align_y(iced::Center))
                .width(Fill)
                .padding([12, 14])
                .on_press(Message::PickScope(i))
                .style(move |_, s| {
                    let mut st = if picked { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) };
                    st.border.radius = 14.0.into();
                    st
                })
                .into()
        }))
        .spacing(4);
        let card = container(
            column![
                text(t!("Ignore conflicts")).size(20),
                text(t!("Ignored conflicts leave the queue. You can bring them back from Ignored.")).size(13).color(c(p.muted)),
                options,
                row![
                    space().width(Fill),
                    button(text(t!("Cancel")).size(14)).padding([10, 18]).on_press(Message::CloseIgnore).style(move |_, s| ghost(p.on_window, s)),
                    button(row![icon(icons::HIDE, 16, p.on_accent), text(t!("Ignore")).size(14).color(c(p.on_accent))].spacing(8).align_y(iced::Center)).padding([10, 18]).on_press(Message::ConfirmIgnore).style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8),
            ]
            .spacing(14),
        )
        .padding(22)
        .width(580)
        .style(move |_| container::Style { shadow: Shadow { color: Color::from_rgba(0.0, 0.0, 0.0, 0.45), offset: Vector::new(0.0, 12.0), blur_radius: 40.0 }, ..surface(p.container_high, p.on_window, 28.0) });
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style { background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))), ..Default::default() })).on_press(Message::CloseIgnore);
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }

    /// Every object the enabled mods define, searchable: who defines it,
    /// and which version the game uses.
    fn lookup_view<'a>(&'a self, p: &'a Palette, a: &'a Analysis) -> Element<'a, Message> {
        const LIMIT: usize = 100;
        let found = a.report.look_up(&self.lookup, LIMIT);
        let mut list = column![].spacing(8);
        for object in &found {
            let winner = object.winner();
            let defs = column(object.definitions.iter().enumerate().map(|(n, d)| {
                let wins = winner.is_some_and(|(w, _)| w == n);
                row![
                    text(format!("#{}", d.mod_position + 1)).font(MONO).size(11).color(c(p.muted)),
                    text(a.names[d.mod_position].as_str()).size(13).width(Fill),
                    text(d.file.clone()).font(MONO).size(11).color(c(p.muted)),
                    if wins { filled_chip(t!("In game"), p.accent, p.on_accent) } else { space().into() },
                ]
                .spacing(10)
                .align_y(iced::Center)
                .into()
            }))
            .spacing(4);
            let conflict = a.report.objects.iter().position(|c| c.category == object.category && c.key == object.key);
            let open: Element<'a, Message> = match conflict {
                Some(i) => button(text(t!("Open conflict")).size(12)).padding([6, 12]).on_press(Message::Select(Item::Object(i))).style(move |_, s| pill(p.container_high, p.on_window, s)).into(),
                None => space().into(),
            };
            list = list.push(
                container(column![row![column![text(object.key.clone()).font(MONO).size(14), text(object.category.clone()).size(11).color(c(p.muted))].spacing(2).width(Fill), open].align_y(iced::Center), defs].spacing(8))
                    .padding([12, 16])
                    .style(move |_| surface(p.container, p.on_window, 16.0)),
            );
        }
        let note = if self.lookup.trim().is_empty() {
            t!("Type part of a name to search every object your enabled mods define")
        } else if found.is_empty() {
            t!("No enabled mod defines an object by that name")
        } else if found.len() >= LIMIT {
            tf!("Only the first {count} are shown. Type more of the name to narrow them.", count = LIMIT)
        } else {
            String::new()
        };
        container(
            column![
                text(t!("Look up objects")).size(20),
                text_input(&t!("building_research_lab_1, tech_lasers, l_english:…"), &self.lookup).on_input(Message::Lookup).padding([10, 16]).style(move |_, _| field(p, 999.0, false)),
                text(note).size(12).color(c(p.muted)),
                scrollable(list).height(Fill),
            ]
            .spacing(12)
            .max_width(900),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| surface(p.container_low, p.on_window, 24.0))
        .into()
    }

    /// What the merged patch holds, which merges went stale since their
    /// mods (or the game) changed, and what to do about those.
    fn patches<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let Some(patch) = &library.patch else {
            return placeholder(p, t!("No merged patch yet"), t!("Saving a merge or keeping a version creates the collection's merged patch, a mod that loads last."));
        };
        let stale_of = |object: Option<&(String, String)>, path: &str| library.stale.iter().position(|s| s.object.as_ref() == object && (object.is_some() || s.path.eq_ignore_ascii_case(path)));
        let entry = |title: String, subtitle: String, object: Option<(String, String)>, path: String| -> Element<'a, Message> {
            let stale = stale_of(object.as_ref(), &path);
            let mut actions = row![].spacing(6).align_y(iced::Center);
            let mut reasons: Element<'a, Message> = space().into();
            if let Some(at) = stale {
                let s = &library.stale[at];
                reasons = text(s.reasons.join(" ")).size(12).color(c(p.warning)).into();
                if s.pick.is_some() {
                    actions = actions.push(button(text(t!("Take the new version")).size(12)).padding([6, 12]).on_press(Message::UpdatePick(at)).style(move |_, st| pill(p.accent, p.on_accent, st)));
                }
                actions = actions.push(button(text(t!("Keep as is")).size(12)).padding([6, 12]).on_press(Message::KeepMerge(at)).style(move |_, st| pill(p.container_high, p.on_window, st)));
            }
            actions = actions.push(button(text(t!("Open")).size(12)).padding([6, 12]).on_press(Message::OpenMerge(object.clone(), path.clone())).style(move |_, st| pill(p.container_high, p.on_window, st)));
            actions = actions.push(button(text(t!("Remove")).size(12).color(c(p.error))).padding([6, 12]).on_press(Message::RemoveMerge(object, path)).style(move |_, st| ghost(p.error, st)));
            let mark: Element<'a, Message> = if stale.is_some() { chip(t!("changed since"), p.warning) } else { chip(t!("up to date"), p.success) };
            container(column![row![column![text(title).font(MONO).size(13), text(subtitle).size(11).color(c(p.muted))].spacing(3).width(Fill), mark, actions].spacing(12).align_y(iced::Center), reasons].spacing(6))
                .padding([12, 16])
                .style(move |_| surface(p.container, p.on_window, 16.0))
                .into()
        };
        let mut list = column![].spacing(8);
        let stale_count = library.stale.iter().filter(|s| !s.untracked).count();
        for m in patch.merges() {
            list = list.push(entry(m.key.clone(), format!("{} · {}", m.category, m.sources.join(", ")), Some((m.category.clone(), m.key.clone())), m.file.clone()));
        }
        for f in patch.files() {
            list = list.push(entry(f.path.clone(), f.sources.join(", "), None, f.path.clone()));
        }
        if patch.merges().is_empty() && patch.files().is_empty() {
            list = list.push(text(t!("Nothing merged yet.")).size(13).color(c(p.muted)));
        }
        let target = patch.target();
        container(
            column![
                row![text(target.name.as_str()).size(20), space().width(Fill), text(tnf!("{count} changed since merged", "{count} changed since merged", count = stale_count)).size(12).color(c(if stale_count > 0 { p.warning } else { p.muted }))].align_y(iced::Center),
                text(t!("The mod that holds your merges, loading last. A merge goes stale when a mod it came from, or the game, changes it; keep it, take the new version, or open it to merge again.")).size(13).color(c(p.muted)),
                scrollable(list).height(Fill),
            ]
            .spacing(12)
            .max_width(900),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| surface(p.container_low, p.on_window, 24.0))
        .into()
    }

    fn ignored<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let card = |label: String, detail: String, msg: Message| -> Element<'a, Message> {
            container(
                row![
                    icon(icons::HIDE, 18, p.muted),
                    column![text(label).size(14), text(detail).size(12).color(c(p.muted))].spacing(2).width(Fill),
                    button(text(t!("Show again")).size(13)).padding([8, 14]).on_press(msg).style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(14)
                .align_y(iced::Center),
            )
            .padding([12, 16])
            .style(move |_| surface(p.container, p.on_window, 16.0))
            .into()
        };
        let rule_card = |label: String| -> Element<'a, Message> {
            let message = Message::UnignoreRule(label.clone());
            container(
                row![
                    icon(icons::HIDE, 18, p.muted),
                    text(label).size(14).width(Fill),
                    button(text(t!("Edit")).size(13)).padding([8, 14]).on_press_maybe(self.analysis.is_some().then_some(Message::OpenRules)).style(move |_, s| pill(p.container_high, p.on_window, s)),
                    button(text(t!("Show again")).size(13)).padding([8, 14]).on_press(message).style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(14)
                .align_y(iced::Center),
            )
            .padding([12, 16])
            .style(move |_| surface(p.container, p.on_window, 16.0))
            .into()
        };
        let mut list = column![].spacing(8);
        for key in &library.settings.ignored {
            let (label, detail) = describe_key(key);
            list = list.push(card(label, detail, Message::UnignoreKey(key.clone())));
        }
        let rules = Rules::parse(&library.settings.ignore_rules);
        let lines: Vec<&str> = library.settings.ignore_rules.lines().collect();
        for shown in rules.shown() {
            let raw = lines.get(shown.line).copied().unwrap_or(shown.pattern.as_str()).trim().to_owned();
            list = list.push(rule_card(raw));
        }
        if let Some(a) = &self.analysis {
            let mut hidden: Vec<(String, usize)> = a
                .report
                .objects
                .iter()
                .filter_map(|c| rules.hiding_object(c, &a.names).map(|line| (c.key.clone(), line)))
                .chain(a.report.files.iter().filter_map(|c| rules.hiding_file(c, &a.names).map(|line| (c.path.clone(), line))))
                .take(60)
                .collect();
            hidden.sort_by_key(|(_, line)| *line);
            for (label, line) in hidden {
                list = list.push(card(label, tf!("Ignored by rule {line}", line = line + 1), Message::OpenRules));
            }
        }
        if library.settings.ignored.is_empty() && rules.is_empty() {
            list = list.push(text(t!("Nothing ignored yet. Ignore a conflict from its action bar.")).size(13).color(c(p.muted)));
        }
        container(column![
            row![text(t!("Ignored")).size(20), space().width(Fill), button(text(t!("Edit rules…")).size(13)).padding([8, 14]).on_press_maybe(self.analysis.is_some().then_some(Message::OpenRules)).style(move |_, s| pill(p.container_high, p.on_window, s))].align_y(iced::Center),
            text(t!("What keeps conflicts out of the queue: single conflicts, whole folders, and ignore rules.")).size(13).color(c(p.muted)),
            scrollable(list).height(Fill)
        ]
        .spacing(12)
        .max_width(760))
            .padding(20)
            .width(Fill)
            .height(Fill)
            .style(move |_| surface(p.container_low, p.on_window, 24.0))
            .into()
    }
}

/// Reads every version of object `i`, and the base game's. Blocking.
fn load_versions(a: &Analysis, i: usize, game_dir: Option<PathBuf>) -> Versions {
    let c = &a.report.objects[i];
    let origins: Vec<(usize, (String, String, PathBuf, String))> =
        c.definitions.iter().filter_map(|d| Some((d.mod_position, (a.ids[d.mod_position].clone(), a.names[d.mod_position].clone(), a.roots[d.mod_position].clone()?, d.file.clone())))).collect();
    let loaded = merge_dialog_load(&c.category, &c.key, game_dir.as_deref(), origins.iter().map(|(_, o)| o.clone()).collect());
    // Which source each read version is, to place the winner and positions.
    let positions: Vec<usize> = loaded.sources.iter().map(|s| origins.iter().find(|(_, o)| o.1 == s.label && o.3 == s.file).map_or(0, |(p, _)| *p)).collect();
    let winner = c.winner().and_then(|(w, reason)| {
        let d = &c.definitions[w];
        loaded.sources.iter().position(|s| s.file == d.file && s.label == a.names[d.mod_position]).map(|at| (at, reason))
    });
    Versions { item: Item::Object(i), vanilla: loaded.vanilla, sources: loaded.sources, positions, prints: loaded.prints, missing: loaded.missing, winner }
}

/// Reads every mod's copy of overridden file `i`, and the base game's.
/// The last mod's copy is the one the game loads. Blocking.
fn load_file_versions(a: &Analysis, i: usize, game_dir: Option<PathBuf>) -> Versions {
    let f = &a.report.files[i];
    let read = |root: &std::path::Path| std::fs::read(root.join(&f.path)).ok().map(|b| String::from_utf8_lossy(&b).trim_start_matches('\u{feff}').to_owned());
    let mut sources = Vec::new();
    let mut positions = Vec::new();
    let mut missing = Vec::new();
    for &m in &f.mods {
        match a.roots[m].as_deref().and_then(read) {
            Some(text) => {
                sources.push(Source { label: a.names[m].clone(), file: f.path.clone(), text });
                positions.push(m);
            }
            None => missing.push(a.names[m].clone()),
        }
    }
    let vanilla = game_dir.as_deref().and_then(read).map(|text| Source { label: "Vanilla".into(), file: f.path.clone(), text });
    let mods: Vec<patch::SourceMod> = f.mods.iter().filter_map(|&m| Some((a.ids[m].clone(), a.names[m].clone(), a.roots[m].clone()?))).collect();
    let prints = patch::file_prints(&f.path, game_dir.as_deref(), &mods);
    let winner = (!sources.is_empty()).then(|| (sources.len() - 1, conflicts::Reason::LoadOrder));
    Versions { item: Item::File(i), vanilla, sources, positions, prints, missing, winner }
}

fn mods_of_object(c: &ObjectConflict) -> BTreeSet<usize> {
    c.definitions.iter().map(|d| d.mod_position).collect()
}

/// What an ignored key covers, for the Ignored list.
fn describe_key(key: &str) -> (String, String) {
    if let Some(rest) = key.strip_prefix("object:") {
        (rest.replacen(':', "/", 1), t!("Object"))
    } else if let Some(rest) = key.strip_prefix("objects-in:") {
        (rest.to_owned(), t!("Every object in this folder"))
    } else if let Some(rest) = key.strip_prefix("files-in:") {
        (rest.to_owned(), t!("Every file in this folder"))
    } else if let Some(rest) = key.strip_prefix("file:") {
        (rest.to_owned(), t!("File"))
    } else {
        (key.to_owned(), String::new())
    }
}

fn banner<'a>(p: &'a Palette, message: String) -> Element<'a, Message> {
    container(row![icon(icons::INFO, 20, p.accent), text(message).size(13)].spacing(12).align_y(iced::Center))
        .padding([14, 16])
        .width(Fill)
        .style(move |_| container::Style { background: Some(Background::Color(alpha(p.accent, 0.14))), ..surface(p.container, p.on_window, 16.0) })
        .into()
}

/// A banner for a validation problem the player has to decide about.
fn warning_banner<'a>(p: &'a Palette, message: String) -> Element<'a, Message> {
    container(row![icon(icons::WARNING, 20, p.warning), text(message).size(13).color(c(p.warning))].spacing(12).align_y(iced::Center))
        .padding([14, 16])
        .width(Fill)
        .style(move |_| container::Style { background: Some(Background::Color(alpha(p.warning, 0.14))), ..surface(p.container, p.on_window, 16.0) })
        .into()
}

/// The editor's text as merge lines: only the final newline is dropped,
/// blank lines in the middle stay part of the resolution.
fn edited_merge_lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

/// Computes one pane's diff, blocks and highlights. Called once per key by
/// [`State::pane_data_for`], not on every redraw: `hunks` is quadratic in
/// the number of lines and a large file has hundreds of them.
fn compute_pane_data(v: &Versions, n: usize, merge: &str, compare: Compare, change: Option<Change>) -> PaneData {
    let source = &v.sources[n];
    let merge = edited_merge_lines(merge);
    // The right-hand pane is the merge draft, not necessarily the version
    // the game uses. When the winner is on the left, that pane stays a
    // read-only copy of the game's version and the right one edits a copy.
    let editable = n == editable_version(v);
    let lines: Vec<String> = if editable { merge.clone() } else { source.text.lines().map(str::to_owned).collect() };
    let as_str: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut block = vec![None; lines.len()];
    let mut differs = vec![false; lines.len()];
    if editable {
        for other in v.sources.iter().enumerate().filter(|(m, _)| *m != n).map(|(_, o)| o) {
            let theirs: Vec<&str> = other.text.lines().collect();
            for h in hunks(&theirs, &merge) {
                h.dst.for_each(|l| differs[l] = true);
            }
        }
    } else {
        for (k, h) in hunks(&as_str, &merge).iter().enumerate() {
            for line in h.src.clone() {
                block[line] = Some(Block { version: n, hunk: k });
                differs[line] = true;
            }
        }
    }
    let mut from_base = vec![false; lines.len()];
    let mut shared = vec![false; lines.len()];
    let base_mode = compare == Compare::Base && v.vanilla.is_some();
    if base_mode && let Some(vanilla) = &v.vanilla {
        let base: Vec<String> = vanilla.text.lines().map(str::to_owned).collect();
        for h in hunks(&as_str, &base) {
            h.src.for_each(|l| from_base[l] = true);
        }
        // Same change: every version changed a line from the base game into
        // this one. A lone brace says nothing, so it never counts.
        let changes: Vec<Vec<String>> = v
            .sources
            .iter()
            .map(|o| {
                let theirs: Vec<&str> = o.text.lines().collect();
                hunks(&theirs, &base).into_iter().flat_map(|h| theirs[h.src].iter().map(|x| x.trim_end().to_owned()).collect::<Vec<_>>()).collect()
            })
            .collect();
        for (l, line) in lines.iter().enumerate().filter(|(l, _)| from_base[*l]) {
            let content = line.trim().trim_matches(['{', '}']).trim();
            shared[l] = !content.is_empty() && changes.iter().all(|c| c.iter().any(|x| x == line.trim_end()));
        }
    }
    // Highlight the selected diff hunk on both sides: its new lines here, or
    // the lines it would replace in the merge pane.
    let mut change_lines = vec![false; lines.len()];
    let diff = diff::lines(&merge.join("\n"), &source.text, true);
    if let Some(h) = change.and_then(|c| diff.hunks.get(c.hunk)) {
        let range = if editable { h.left.clone() } else { h.right.clone() };
        for line in range {
            if line < change_lines.len() {
                change_lines[line] = true;
            }
        }
    }
    PaneData {
        lines,
        block,
        differs,
        from_base,
        shared,
        change_lines,
        diff,
    }
}

/// Keeps the model's answer when validation rejected it, so the player can
/// review it or use it deliberately. The structured problems are added
/// when the summary doesn't already say them.
fn ai_draft(checked: ai::Checked) -> AiDraft {
    let problem = match &checked.script {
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
    let script = checked.script.unwrap_or(checked.merged.script);
    AiDraft { script, notes: checked.merged.notes, problem }
}

/// The base game's version, for reference: read-only and narrower.
fn base_pane<'a>(p: &'a Palette, vanilla: &'a Source, version: Option<&'a str>, pane: usize) -> Element<'a, Message> {
    let rows = column(vanilla.text.lines().enumerate().map(|(k, line)| {
        row![text(format!("{:>3}", k + 1)).font(MONO).size(12).color(alpha(p.muted, 0.6)), text(line.replace('\t', "    ")).font(MONO).size(12.5).color(c(p.muted)).wrapping(text::Wrapping::None)].spacing(12).height(20).align_y(iced::Center).into()
    }));
    container(
        column![
            row![
                container(icon(icons::GAMES, 14, p.muted)).padding([5, 7]).style(move |_| surface(p.container_high, p.muted, 999.0)),
                column![text(t!("Base game")).size(15), text(version.map_or_else(|| vanilla.file.clone(), |v| format!("Stellaris {v}"))).font(MONO).size(11).color(c(p.muted))].spacing(2).width(Fill),
            ]
            .spacing(10)
            .align_y(iced::Center),
            container(
                scrollable(container(rows).padding([8, 12]))
                    .id(pane_id(pane))
                    .on_scroll(move |viewport| Message::Scrolled(pane, viewport.absolute_offset().y))
                    .direction(scrollable::Direction::Both { vertical: scrollable::Scrollbar::default(), horizontal: scrollable::Scrollbar::default() })
                    .width(Fill)
                    .height(Fill),
            )
                .width(Fill)
                .height(Fill)
                .style(move |_| surface(p.window, p.on_window, 12.0)),
        ]
        .spacing(12),
    )
    .padding(16)
    .width(Length::FillPortion(1))
    .height(Fill)
    .style(move |_| surface(p.container_low, p.on_window, 20.0))
    .into()
}

/// Takes diff hunk `hunk` of `other` into `merge` (Take Change).
fn take_change(merge: &str, other: &str, hunk: usize) -> Option<String> {
    let d = diff::lines(merge, other, true);
    let h = d.hunks.get(hunk)?;
    Some(diff::take(merge, other, h))
}

/// The blocks where `src` and `dst` differ, in order, by the longest
/// common run of lines. Trailing spaces don't count; indentation does, or
/// a nested `}` would match the object's closing one.
pub fn hunks<S: AsRef<str>>(src: &[&str], dst: &[S]) -> Vec<Hunk> {
    let (n, m) = (src.len(), dst.len());
    let same = |i: usize, j: usize| src[i].trim_end() == dst[j].as_ref().trim_end();
    // lcs[i][j]: the longest common run of src[i..] and dst[j..].
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if same(i, j) { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    while i < n || j < m {
        if i < n && j < m && same(i, j) {
            if let Some((si, sj)) = open.take() {
                out.push(Hunk { src: si..i, dst: sj..j });
            }
            i += 1;
            j += 1;
            continue;
        }
        open.get_or_insert((i, j));
        if j < m && (i == n || lcs[i][j + 1] >= lcs[i + 1][j]) {
            j += 1;
        } else {
            i += 1;
        }
    }
    if let Some((si, sj)) = open {
        out.push(Hunk { src: si..n, dst: sj..m });
    }
    balance(out, src, dst)
}

/// Widens each block until its braces balance on both sides, so a block
/// is whole objects: the diff alone would leave a block's closing `}`
/// out, since another block's `}` matches it, and adding the block would
/// then land inside the merge's next object. Blocks that come to touch
/// are joined.
fn balance<S: AsRef<str>>(hunks: Vec<Hunk>, src: &[&str], dst: &[S]) -> Vec<Hunk> {
    let depth = |lines: &mut dyn Iterator<Item = &str>| -> i32 { lines.map(|l| l.split('#').next().unwrap_or("")).map(|l| l.matches('{').count() as i32 - l.matches('}').count() as i32).sum() };
    let same = |i: usize, j: usize| src[i].trim_end() == dst[j].as_ref().trim_end();
    let mut out: Vec<Hunk> = Vec::new();
    for (k, mut h) in hunks.iter().cloned().enumerate() {
        let (next_src, next_dst) = hunks.get(k + 1).map_or((src.len(), dst.len()), |n| (n.src.start, n.dst.start));
        let (prev_src, prev_dst) = out.last().map_or((0, 0), |p| (p.src.end, p.dst.end));
        loop {
            let ds = depth(&mut src[h.src.clone()].iter().copied());
            let dd = depth(&mut dst[h.dst.clone()].iter().map(|l| l.as_ref()));
            if (ds > 0 || dd > 0) && h.src.end < next_src && h.dst.end < next_dst && same(h.src.end, h.dst.end) {
                h.src.end += 1;
                h.dst.end += 1;
            } else if (ds < 0 || dd < 0) && h.src.start > prev_src && h.dst.start > prev_dst && same(h.src.start - 1, h.dst.start - 1) {
                h.src.start -= 1;
                h.dst.start -= 1;
            } else {
                break;
            }
        }
        match out.last_mut() {
            Some(last) if last.src.end >= h.src.start && last.dst.end >= h.dst.start => {
                last.src.end = last.src.end.max(h.src.end);
                last.dst.end = last.dst.end.max(h.dst.end);
            }
            _ => out.push(h),
        }
    }
    out
}

fn status_look(p: &Palette, s: Status) -> (String, Rgb) {
    match s {
        Status::NeedsMerge => (t!("Needs merge"), p.error),
        Status::Simple => (t!("Simple"), p.warning),
        Status::File => (t!("File"), p.accent),
        Status::Done => (t!("Done"), p.success),
    }
}

fn placeholder<'a>(p: &'a Palette, title: String, about: String) -> Element<'a, Message> {
    container(column![text(title).size(20), text(about).size(13).color(c(p.muted))].spacing(8).max_width(640)).padding(20).width(Fill).height(Fill).style(move |_| surface(p.container_low, p.on_window, 24.0)).into()
}

fn initials(name: &str) -> String {
    name.split_whitespace().filter_map(|w| w.chars().next()).filter(|c| c.is_alphanumeric()).take(3).collect()
}

/// A mod's name short enough for a button.
fn short(name: &str) -> String {
    let first: Vec<&str> = name.split_whitespace().take(2).collect();
    let s = first.join(" ");
    if s.len() < name.len() { format!("{}…", s.trim_end_matches(['\'', 's'])) } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_changed_added_and_removed_blocks() {
        let src = ["a", "b", "x", "c", "y", "z"];
        let dst = ["a", "b", "c", "w", "d"];
        assert_eq!(hunks(&src, &dst), vec![Hunk { src: 2..3, dst: 2..2 }, Hunk { src: 4..6, dst: 3..5 }]);
        assert_eq!(hunks(&["a"], &["a"]), vec![]);
    }

    #[test]
    fn take_change_copies_one_hunk_from_the_other_version() {
        let merge = "a\nb\nc\n";
        let other = "a\nB\nc\n";
        assert_eq!(take_change(merge, other, 0).as_deref(), Some("a\nB\nc\n"));
        assert_eq!(take_change(merge, merge, 0), None, "no hunk when they agree");
        // With two hunks, only the picked one is copied across.
        let other = "A\nb\nC\n";
        assert_eq!(take_change(merge, other, 0).as_deref(), Some("A\nb\nc\n"));
        assert_eq!(take_change(merge, other, 1).as_deref(), Some("a\nb\nC\n"));
        assert_eq!(take_change(merge, other, 2), None);
    }

    #[test]
    fn blocks_are_whole_objects() {
        let theirs = ["x = {", "\tcost = 300", "\tgpm = {", "\t\ta = 1", "\t}", "}"];
        let ours = ["x = {", "\tcost = 250", "\tecc = {", "\t\tb = 2", "\t}", "}"];
        let h = hunks(&theirs, &ours);
        // The `gpm` block takes its own closing brace with it.
        assert!(h.iter().any(|h| h.src.contains(&2) && h.src.contains(&4)), "{h:?}");
    }

    #[test]
    fn scroll_sync_passes_an_offset_to_the_other_panes() {
        let mut sync = ScrollSync::default();
        assert_eq!(sync.sync(1, 120.0, 3), vec![0, 2]);
        // The panes just scrolled report the same offset back: no echo loop.
        assert_eq!(sync.sync(0, 120.0, 3), Vec::<usize>::new());
        assert_eq!(sync.sync(2, 120.4, 3), Vec::<usize>::new());
        // Scrolling another pane at a new offset takes ownership of the sync.
        assert_eq!(sync.sync(2, 240.0, 3), vec![0, 1]);
        assert_eq!(sync.sync(1, 240.0, 3), Vec::<usize>::new());
        sync.reset();
        assert_eq!(sync.sync(0, 240.0, 3), vec![1, 2]);
    }

    #[test]
    fn scroll_sync_ignores_offsets_that_cannot_be_used() {
        let mut sync = ScrollSync::default();
        assert_eq!(sync.sync(0, f32::NAN, 2), Vec::<usize>::new());
        assert_eq!(sync.sync(0, f32::INFINITY, 2), Vec::<usize>::new());
        assert_eq!(sync.sync(0, 12.0, 2), vec![1]);
        assert_eq!(sync.sync(1, 12.2, 2), Vec::<usize>::new());
    }

    #[test]
    fn pane_ids_are_stable_and_distinct() {
        assert_eq!(pane_id(2), pane_id(2));
        assert_ne!(pane_id(0), pane_id(1));
    }

    fn checked(script: Result<String, String>) -> ai::Checked {
        ai::Checked {
            merged: ai::Merged { script: "kept = 1".into(), notes: "combined".into(), usage: None },
            script,
            problems: Vec::new(),
            retried: false,
            scripts: Vec::new(),
        }
    }

    #[test]
    fn ai_draft_keeps_a_rejected_answer_and_every_problem() {
        use drukhal_core::merge::validate::{Problem, ProblemKind, Severity};
        let mut answer = checked(Err("Missing additions from Mod B".into()));
        answer.problems.push(Problem {
            severity: Severity::Error,
            kind: ProblemKind::DroppedAddition,
            message: "Missing additions from Mod B: x".into(),
            source_label: Some("Mod B".into()),
        });
        let draft = ai_draft(answer);
        assert_eq!(draft.script, "kept = 1", "the rejected answer is still available");
        assert_eq!(draft.notes, "combined");
        let problem = draft.problem.unwrap();
        assert!(problem.contains("Missing additions from Mod B"), "{problem}");
        assert!(problem.contains("Missing additions from Mod B: x"), "{problem}");
    }

    #[test]
    fn ai_draft_accepts_a_valid_answer() {
        let draft = ai_draft(checked(Ok("clean = 1".into())));
        assert_eq!(draft.script, "clean = 1");
        assert_eq!(draft.notes, "combined");
        assert_eq!(draft.problem, None);
    }

    #[test]
    fn editing_keeps_blank_lines_and_drops_only_the_last_newline() {
        assert_eq!(edited_merge_lines("a\n\nb\n"), vec!["a", "", "b"]);
        assert_eq!(edited_merge_lines("a\n\nb"), vec!["a", "", "b"]);
        assert!(edited_merge_lines("").is_empty());
    }

    #[test]
    fn line_tints_follow_the_cached_diff_flags() {
        let data = PaneData {
            lines: vec!["a".into(), "b".into(), "c".into(), "d".into()],
            differs: vec![false, true, false, false],
            from_base: vec![false, false, true, true],
            shared: vec![false, false, false, true],
            change_lines: vec![false, false, false, true],
            ..PaneData::default()
        };
        assert_eq!(line_tints(&data, false), vec![LineTint::Plain, LineTint::Differs, LineTint::Plain, LineTint::Change]);
        assert_eq!(line_tints(&data, true), vec![LineTint::Plain, LineTint::Plain, LineTint::FromBase, LineTint::Change]);
        let mut base = data.clone();
        base.change_lines = vec![false; 4];
        assert_eq!(line_tints(&base, true), vec![LineTint::Plain, LineTint::Plain, LineTint::FromBase, LineTint::Shared]);
        assert_eq!(line_tints(&base, false)[1], LineTint::Differs);
    }

    #[test]
    fn pane_highlighter_colours_each_line_in_order() {
        let red = Color::from_rgb(1.0, 0.0, 0.0);
        let blue = Color::from_rgb(0.0, 0.0, 1.0);
        let settings = PaneHighlight { colors: vec![None, Some(red), Some(blue)] };
        let mut highlighter = PaneHighlighter::new(&settings);
        assert_eq!(highlighter.highlight_line("a").next(), None);
        assert_eq!(highlighter.highlight_line("bb").collect::<Vec<_>>(), vec![(0..2, red)]);
        assert_eq!(highlighter.current_line(), 2);
        assert_eq!(highlighter.highlight_line("ccc").collect::<Vec<_>>(), vec![(0..3, blue)]);
        // A change further up re-feeds the lines from there.
        highlighter.change_line(1);
        assert_eq!(highlighter.current_line(), 1);
        assert_eq!(highlighter.highlight_line("bb").collect::<Vec<_>>(), vec![(0..2, red)]);
        // New diff settings make every line be coloured again.
        highlighter.update(&PaneHighlight { colors: vec![Some(blue), None, None] });
        assert_eq!(highlighter.current_line(), 0);
        assert_eq!(highlighter.highlight_line("a").collect::<Vec<_>>(), vec![(0..1, blue)]);
    }

    #[test]
    fn block_at_line_finds_the_clicked_or_nearest_block() {
        let data = PaneData {
            lines: vec!["a".into(), "b".into(), "c".into()],
            block: vec![Some(Block { version: 1, hunk: 0 }), None, Some(Block { version: 1, hunk: 1 })],
            ..PaneData::default()
        };
        assert_eq!(block_at_line(&data, 0), Some(Block { version: 1, hunk: 0 }));
        assert_eq!(block_at_line(&data, 1), Some(Block { version: 1, hunk: 0 }), "the block above wins a tie");
        assert_eq!(block_at_line(&data, 2), Some(Block { version: 1, hunk: 1 }));
        assert_eq!(block_at_line(&PaneData::default(), 2), None);
    }

    fn sample_versions() -> Versions {
        let source = |label: &str, text: &str| Source { label: label.into(), file: "f.txt".into(), text: text.into() };
        Versions {
            item: Item::Object(0),
            vanilla: None,
            sources: vec![source("A", "a\nb\n"), source("B", "a\nx\n")],
            positions: vec![0, 1],
            prints: Vec::new(),
            missing: Vec::new(),
            winner: Some((0, conflicts::Reason::LastFile)),
        }
    }

    #[test]
    fn a_winner_on_the_left_stays_read_only_while_the_right_edits_a_copy() {
        let versions = sample_versions(); // A (the winner) is on the left
        let merge = "a\nx";
        assert_eq!(editable_version(&versions), 1, "the right pane is the draft");
        let read_only = compute_pane_data(&versions, 0, merge, Compare::Merge, None);
        assert_eq!(read_only.lines, vec!["a", "b"], "the left pane shows the game's version");
        assert!(read_only.block.iter().flatten().any(|b| *b == Block { version: 0, hunk: 0 }));
        assert!(read_only.differs[1], "the changed line is highlighted");
        let draft = compute_pane_data(&versions, 1, merge, Compare::Merge, None);
        assert_eq!(draft.lines, vec!["a", "x"], "the right pane edits the merge");
        assert!(draft.block.iter().all(Option::is_none), "it has no blocks of its own");
    }

    #[test]
    fn pane_data_finds_blocks_and_is_cached_until_the_merge_changes() {
        let versions = sample_versions();
        let merge = "a\nx";
        let data = compute_pane_data(&versions, 0, merge, Compare::Merge, None);
        assert!(data.block.iter().flatten().any(|b| *b == Block { version: 0, hunk: 0 }));
        assert!(data.differs[1], "the changed line is highlighted");
        assert!(!data.differs[0], "a shared line is not");

        let mut state = State::new();
        state.selected = Some(Item::Object(0));
        state.versions = Some(Arc::new(versions));
        let first = state.pane_data_for(0);
        assert!(Arc::ptr_eq(&first, &state.pane_data_for(0)), "a redraw reuses the cached diff");
        state.change = Some(Change { version: 0, hunk: 0 });
        assert!(!Arc::ptr_eq(&first, &state.pane_data_for(0)), "a new selection needs new highlights");
    }
}
