//! The Conflicts mode: the conflicts the last scan found, each one's
//! versions side by side with the one the game uses marked, and resolving
//! them into the collection's merged patch. Mod management stays in the
//! Mods mode.
//!
//! The version the game uses is the merge being built. A highlighted block
//! in another version can be added above or below the merge's matching
//! block, or replace it: from its right-click menu, or from the keyboard
//! (`Alt+[` `Alt+]` between blocks, then `Alt+A`, `Alt+B` or `Alt+R`). Comparing with the base
//! game shows what each mod changed from vanilla instead.

mod folding;
mod images;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use drukhal_core::diff::{self, Diff};
use drukhal_core::merge::ai;
use drukhal_core::merge::conflicts::{self, FileConflict, ObjectConflict};
use drukhal_core::merge::ignore_rules::Rules;
use drukhal_core::merge::inline_scripts::{self, InlineScriptComparison};
use drukhal_core::merge::patch::{self, Print};
use drukhal_core::merge::scan::{self, Analysis, Ignores};
use drukhal_core::merge::source::Source;
use drukhal_core::merge::validate::Validation;
use drukhal_core::merge_dialog::load as merge_dialog_load;
use iced::futures::SinkExt;
use iced::keyboard;
use iced::widget::{button, column, container, mouse_area, opaque, pin, row, scrollable, space, stack, text, text_editor, text_input, tooltip};
use iced::{Background, Border, Color, Element, Fill, Length, Point, Shadow, Task, Vector};

use crate::code_editor::{self, code_editor};
use crate::library::Library;
use crate::palette::{Palette, Rgb};
use crate::style::{
    DISPLAY, MONO, alpha, c, card, centered, chip, filled_chip, filter_chip, floating_bar, ghost, icon, icons, info_chip, panel, pill, search_field, segment,
    segment_track, surface,
};
use folding::Folding;

/// The most queue rows drawn at once; search narrows the rest.
const QUEUE_LIMIT: usize = 300;

const MEME_INTERVAL: Duration = Duration::from_secs(8);
const MEME_COUNT: usize = 16;

/// What the all-resolved screen says, one line at a time.
fn memes() -> [String; MEME_COUNT] {
    [
        t!("Blorg approves of this load order."),
        t!("The Tiyanki are grazing peacefully. No conflicts to disturb them."),
        t!("The Prethoryn Scourge arrived, saw a clean load order, and left."),
        t!("The end of the cycle is nigh, but at least your mods merge."),
        t!("Fanatic Purifiers checked every file and found nothing to purge."),
        t!("The Contingency woke up, scanned your mods and went back to sleep."),
        t!("The Fallen Empires have nothing to awaken over here."),
        t!("Year 2400, zero conflicts, and somehow it still lags."),
        t!("A new hyperlane has been discovered: straight to a clean load order."),
        t!("Even the space amoeba is impressed."),
        t!("Every pop is a hivemind of opinions, but your mods agree."),
        t!("The Shroud whispers: nothing overrides anything anymore."),
        t!("Feature, not a bug. The bug was the conflict, and it is gone."),
        t!("Your mod list now runs on pure vibes and valid syntax."),
        t!("The Galactic Community passes a resolution: this list is fine."),
        t!("Somewhere, a Grand Admiral nods slowly at your load order."),
    ]
}

/// The message to start on, spread over the list by the clock.
fn start_meme(seconds: u64, count: usize) -> usize {
    (seconds % count.max(1) as u64) as usize
}

fn celebrates(total: usize, done: usize, inspecting: bool) -> bool {
    total > 0 && done == total && !inspecting
}

fn next_meme(current: usize, count: usize) -> usize {
    (current + 1) % count.max(1)
}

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
    /// Merged, but a mod it came from, or the game, changed since.
    Stale,
    Done,
    /// Hidden from the queue unless Show Ignored is on.
    Ignored,
}

impl Status {
    /// Whether the conflict still waits for the player.
    fn is_open(self) -> bool {
        !matches!(self, Status::Done | Status::Ignored)
    }
}

/// What hides an ignored conflict, which decides how it can be shown again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// Its own key is in the settings.
    Item,
    /// Its whole folder's key is.
    Folder,
    /// An ignore rule, by line.
    Rule(usize),
    /// Its later mods depend on the earlier ones, as patches do.
    Dependencies,
}

type Standing = Rc<HashMap<Item, Status>>;

/// What Stop Ignoring can do about a conflict, by what hides it. Only its own
/// key is ever removed: the folder's belongs to the folder's heading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopIgnoring {
    RemoveKey,
    UseFolderHeading,
    EditRules,
}

fn stop_ignoring(why: Why) -> StopIgnoring {
    match why {
        Why::Item => StopIgnoring::RemoveKey,
        Why::Folder => StopIgnoring::UseFolderHeading,
        Why::Rule(_) | Why::Dependencies => StopIgnoring::EditRules,
    }
}

/// The conflicts of one folder under a heading in the queue.
struct Group {
    title: String,
    /// The settings key that ignores the whole folder.
    key: String,
    /// The folder an ignore rule can be made for; none for the root.
    folder: Option<String>,
    items: Vec<Item>,
}

/// What a queue row says about its conflict, which only a scan changes.
struct RowLabel {
    mods: String,
    /// The mod whose version the game uses.
    winner: Option<String>,
    /// Every mod's file, for the row's tooltip.
    hover: String,
}

/// Which of the two outer versions a chord picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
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
    /// For each source, the inline scripts it and the version the game uses
    /// differ on.
    pub inline: Vec<Vec<InlineScriptComparison>>,
}

impl std::fmt::Debug for Versions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Versions")
            .field("item", &self.item)
            .field("sources", &self.sources.len())
            .finish()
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

/// The inline script sheet's editable right-hand side.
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

fn search_id() -> iced::widget::Id {
    iced::widget::Id::new("conflicts-search")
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
        patch::VANILLA
    } else {
        &file.source_label
    };
    Print::new(id, &file.source_label, &file.path, &file.text)
}

/// An AI merge running or finished for the selected object.
#[derive(Debug, Clone)]
enum Ai {
    Running,
    /// The model's notes on what it combined.
    Notes(String),
    /// Validation rejected the answer; the draft is kept for review and
    /// goes into the editable merge only after the player confirms it.
    Rejected {
        script: String,
        notes: String,
        scripts: Vec<ai::MergedScript>,
        rejection: Rejection,
    },
    /// The player chose to use a rejected draft anyway.
    Overridden {
        problem: String,
    },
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
    /// The reader scrolled up from the end, so new text mustn't pull the
    /// view down.
    detached: bool,
}

/// Longest thought the collapsed header previews.
const HEADER_CHARS: usize = 160;

/// Cut `text` to at most `max` characters, ending in an ellipsis when cut.
fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.to_owned(),
    }
}

/// Cut `text` to its last `max` characters, starting with an ellipsis when cut.
fn truncate_start(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let keep = max.saturating_sub(1);
    format!("…{}", text.chars().skip(count - keep).collect::<String>())
}

const PANE_GAP: f32 = 12.0;
/// The narrowest a mod's pane gets before the mod panes scroll sideways.
const MOD_PANE_MIN: f32 = 320.0;
/// The narrowest the merge draft gets once the mod panes start to scroll.
const DRAFT_PANE_MIN: f32 = 420.0;
const BAR_HEIGHT: f32 = 40.0;
const PREVIEW_ROW: f32 = 16.0;
/// More mods than this and "Keep …" becomes one dropdown instead of a button each.
const KEEP_BUTTONS_MAX: usize = 4;

/// How the diff view divides its width between the mod panes and the draft.
struct PaneLayout {
    /// The area the mod panes share.
    block: Length,
    mod_width: Length,
    base_width: Length,
    draft: Length,
    /// Whether the mod panes sit in a sideways scroll.
    scroll: bool,
    /// Rough widths in pixels, to size what a header can show.
    mod_px: f32,
    draft_px: f32,
}

fn pane_layout(width: f32, mods: usize, base: bool) -> PaneLayout {
    let panes = mods + usize::from(base);
    let portions = 2 * mods + usize::from(base);
    let gaps = PANE_GAP * panes.saturating_sub(1) as f32;
    let share = (width - PANE_GAP) * portions as f32 / (portions + 2) as f32;
    let flat_mod = (share - gaps) * 2.0 / portions as f32;
    if flat_mod >= MOD_PANE_MIN {
        return PaneLayout {
            block: Length::FillPortion(portions as u16),
            mod_width: Length::FillPortion(2),
            base_width: Length::FillPortion(1),
            draft: Length::FillPortion(2),
            scroll: false,
            mod_px: flat_mod,
            draft_px: (width - PANE_GAP) * 2.0 / (portions + 2) as f32,
        };
    }
    let draft = (width * 0.4).max(DRAFT_PANE_MIN);
    let room = (width - draft - PANE_GAP).max(0.0);
    let scroll = MOD_PANE_MIN * panes as f32 + gaps > room;
    PaneLayout {
        block: Fill,
        mod_width: if scroll { Length::Fixed(MOD_PANE_MIN) } else { Length::FillPortion(2) },
        base_width: if scroll { Length::Fixed(MOD_PANE_MIN) } else { Length::FillPortion(1) },
        draft: Length::Fixed(draft),
        scroll,
        mod_px: if scroll { MOD_PANE_MIN } else { (room - gaps) * 2.0 / portions as f32 },
        draft_px: draft,
    }
}

/// The height of the row of change bars, with `preview` lines under the selected one.
fn bars_height(preview: usize) -> f32 {
    if preview == 0 {
        return BAR_HEIGHT;
    }
    BAR_HEIGHT + 6.0 + 16.0 + preview as f32 * PREVIEW_ROW + (preview - 1) as f32 * 2.0
}

/// A choice in the "Keep …" dropdown.
#[derive(Clone, PartialEq)]
struct KeepChoice {
    index: usize,
    label: String,
}

impl std::fmt::Display for KeepChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

/// The model's JSON answer with its string escapes shown as they read. Only
/// for display: a trailing lone backslash (an escape cut mid-stream) and
/// unknown escapes are kept as they are.
fn readable_answer(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.clone().next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(_) => {
                out.push('\\');
                continue;
            }
            None => {
                out.push('\\');
                continue;
            }
        }
        chars.next();
    }
    out
}

impl AiProgress {
    /// Fold a streamed piece in. Thinking after an answer means the model
    /// was asked to retry, so the rejected answer is dropped.
    fn push(&mut self, progress: ai::Progress) {
        match progress {
            ai::Progress::Thinking(text) => {
                if !self.output.is_empty() {
                    self.output.clear();
                }
                self.thinking.push_str(&text);
            }
            ai::Progress::Output(text) => self.output.push_str(&text),
        }
    }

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
            .map(|line| truncate_chars(line, HEADER_CHARS))
            .unwrap_or_default()
    }
}

/// One key into the pane's cached diff data. The merge text is part of the
/// key: editing it invalidates every pane's highlighting and block menu. The
/// selected difference is not: moving it only changes which lines are lit.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PaneKey {
    item: Item,
    version: usize,
    merge: String,
    compare: Compare,
    ignore_spacing: bool,
}

/// Everything a version pane needs to draw, computed once per key.
#[derive(Debug, Clone, Default)]
struct PaneData {
    lines: Vec<String>,
    block: Vec<Option<Block>>,
    differs: Vec<bool>,
    from_base: Vec<bool>,
    shared: Vec<bool>,
    diff: Diff,
    /// The merge against the base game, for the draft pane when the base
    /// game is shown: what its reference pane scrolls by.
    base_diff: Diff,
    /// The runs of the version's lines Changed Lines Only folds away.
    fold_runs: Vec<Range<usize>>,
}

/// Why one line of a version pane is tinted. The cached diff flags above
/// are turned into a translucent background for each line.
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
    /// The marker standing for a folded run of lines.
    Folded,
}

impl LineTint {
    fn color(self, p: &Palette) -> Option<Color> {
        match self {
            Self::Plain => None,
            Self::Folded => Some(alpha(p.outline, 0.25)),
            Self::Differs => Some(alpha(p.error, 0.22)),
            Self::Shared => Some(alpha(p.success, 0.22)),
            Self::FromBase => Some(alpha(p.accent, 0.18)),
            Self::Change => Some(alpha(p.warning, 0.34)),
        }
    }
}

/// Turns a pane's cached diff data into one tint per line, with the lines of
/// the selected difference (`lit`) marked. Kept separate so the tinting can
/// be tested without a renderer.
fn line_tints(data: &PaneData, base_mode: bool, lit: Range<usize>) -> Vec<LineTint> {
    (0..data.lines.len())
        .map(|k| {
            if lit.contains(&k) {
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

/// One line of the change preview: normal text on a tinted background.
fn preview_row<'a>(line: String, p: &'a Palette, tint: Color) -> Element<'a, Message> {
    container(
        text(line.replace('\t', "    "))
            .font(MONO)
            .size(11)
            .color(c(p.on_window))
            .wrapping(text::Wrapping::None),
    )
    .padding([0, 4])
    .width(Fill)
    .height(PREVIEW_ROW)
    .clip(true)
    .style(move |_| container::Style {
        background: Some(Background::Color(tint)),
        ..Default::default()
    })
    .into()
}

/// The lines a change bar previews for hunk `hunk`: what the merge has there
/// (`false`) and what `source` would put in its place (`true`).
fn preview_lines(d: &Diff, source: &Source, merge: &[String], hunk: usize) -> Vec<(String, bool)> {
    let Some(h) = d.hunks.get(hunk) else { return Vec::new() };
    let from = merge
        .iter()
        .skip(h.left.start)
        .take(h.left.end.saturating_sub(h.left.start))
        .take(6)
        .map(|line| (format!("− {line}"), false));
    let to = source
        .text
        .lines()
        .skip(h.right.start)
        .take(h.right.end.saturating_sub(h.right.start))
        .take(6)
        .map(|line| (format!("+ {line}"), true));
    from.chain(to).collect()
}

/// The dedicated merge pane, just past the read-only source panes. Keeping
/// it separate means every mod's actual version stays visible, including the
/// one whose copy seeds the draft.
fn editable_version(v: &Versions) -> usize {
    v.sources.len()
}

/// The block under (or nearest to) a line of a read-only pane. A right-click
/// can land on a line outside any block; that falls back to the closest one.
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

/// A hand-edited file merge may leave a mod's changes out on purpose, so
/// dropped additions don't block saving; every other error does. Returns the
/// note naming the mods whose changes were left out.
fn manual_file_check(checked: &Validation) -> Result<Option<String>, String> {
    use drukhal_core::merge::validate::{ProblemKind, Severity};
    let blocking: Vec<&str> = checked
        .problems
        .iter()
        .filter(|p| p.severity == Severity::Error && p.kind != ProblemKind::DroppedAddition)
        .map(|p| p.message.as_str())
        .collect();
    if !blocking.is_empty() {
        return Err(blocking.join("; "));
    }
    let mut mods: Vec<&str> = checked
        .problems
        .iter()
        .filter(|p| p.kind == ProblemKind::DroppedAddition)
        .filter_map(|p| p.source_label.as_deref())
        .collect();
    mods.dedup();
    Ok((!mods.is_empty()).then(|| tf!("Left out: changes from {mods}", mods = mods.join(", "))))
}

fn is_script_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".txt", ".gui", ".gfx"].iter().any(|ext| lower.ends_with(ext))
}

/// What a right-click menu was opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuKind {
    /// A block of a read-only version pane, with the text actions.
    Block(Block),
    /// A pane's text actions alone: a read-only pane away from any block, or
    /// (for the editable pane) the merge draft's edit menu.
    Text(usize),
}

/// The model's answer, with the problem that made validation reject it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiDraft {
    pub script: String,
    pub notes: String,
    /// Merged inline scripts that replace base game ones, saved with the object.
    pub scripts: Vec<ai::MergedScript>,
    pub problem: Option<Rejection>,
}

/// Why validation rejected a draft: a one-line summary for the banner and
/// the full list for the collapsible details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// Additions dropped from each mod, as (mod, count).
    dropped: Vec<(String, usize)>,
    /// The first problem as one short line; the summary when `dropped` is empty.
    first: String,
    /// Errors besides the dropped additions.
    others: usize,
    details: String,
}

impl Rejection {
    fn from_checked(checked: &ai::Checked, summary: &str) -> Self {
        use drukhal_core::merge::validate::{ProblemKind, Severity};
        let mut dropped: Vec<(String, usize)> = Vec::new();
        let mut details: Vec<String> = Vec::new();
        let mut first = None;
        let mut others = 0;
        for problem in &checked.problems {
            let missing = match (&problem.kind, &problem.source_label) {
                (ProblemKind::DroppedAddition, Some(label)) => parse_missing(&problem.message, label),
                _ => None,
            };
            match missing {
                Some((items, count)) => {
                    match dropped.iter_mut().find(|(name, _)| *name == problem.source_label.clone().unwrap_or_default()) {
                        Some((_, total)) => *total += count,
                        None => dropped.push((problem.source_label.clone().unwrap_or_default(), count)),
                    }
                    details.push(missing_details(problem.source_label.as_deref().unwrap_or_default(), &items, count));
                }
                None => {
                    if problem.severity == Severity::Error {
                        others += 1;
                        if first.is_none() {
                            first = Some(problem.message.clone());
                        }
                    }
                    details.push(problem.message.clone());
                }
            }
        }
        if details.is_empty() {
            details.push(summary.to_owned());
        }
        let first = first.unwrap_or_else(|| summary.to_owned());
        let first = first.lines().next().unwrap_or_default().to_owned();
        Self {
            dropped,
            first: truncate_chars(&first, HEADER_CHARS),
            others,
            details: details.join("\n\n"),
        }
    }

    /// "12 changes from A, 1 change from B", when additions were dropped.
    fn dropped_text(&self) -> Option<String> {
        if self.dropped.is_empty() {
            return None;
        }
        let parts: Vec<String> = self
            .dropped
            .iter()
            .map(|(name, count)| {
                tnf!(
                    "{count} change from {name}",
                    "{count} changes from {name}",
                    count = *count,
                    name = name.as_str()
                )
            })
            .collect();
        Some(parts.join(", "))
    }

    /// "2 other problems": the errors besides the dropped additions, so the
    /// one-line summary doesn't leave them to the details.
    fn others_text(&self) -> Option<String> {
        (self.others > 0).then(|| tnf!("{count} other problem", "{count} other problems", count = self.others))
    }

    /// What the player is told when they use the draft anyway.
    fn reason(&self) -> String {
        match (self.dropped_text(), self.others_text()) {
            (Some(text), Some(others)) => tf!("it left out {changes} and has {others}", changes = text.as_str(), others = others.as_str()),
            (Some(text), None) => tf!("it left out {changes}", changes = text.as_str()),
            (None, _) => self.first.clone(),
        }
    }
}

/// The sampled items and the total count from a "Missing additions from
/// {name}: a, b (+N more)" message.
fn parse_missing(message: &str, name: &str) -> Option<(Vec<String>, usize)> {
    let marker = format!("{name}: ");
    let rest = &message[message.find(&marker)? + marker.len()..];
    let (list, more) = match rest.rfind(" (+") {
        Some(at) => {
            let tail = &rest[at + 3..];
            let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
            (&rest[..at], digits.parse::<usize>().ok()?)
        }
        None => (rest, 0),
    };
    let items: Vec<String> = list.split(", ").filter(|item| !item.is_empty()).map(str::to_owned).collect();
    if items.is_empty() {
        return None;
    }
    let count = items.len() + more;
    Some((items, count))
}

/// One mod's dropped additions, one per line, without the leading object
/// folder they all share.
fn missing_details(name: &str, items: &[String], count: usize) -> String {
    let first = items[0].split_once('/').map(|(head, _)| head);
    let shared = first.filter(|head| items.iter().all(|item| item.strip_prefix(head).is_some_and(|rest| rest.starts_with('/'))));
    let mut lines = Vec::new();
    lines.push(match shared {
        Some(head) => tf!("Missing from {name}, under {prefix}/:", name = name, prefix = head),
        None => tf!("Missing from {name}:", name = name),
    });
    for item in items {
        let item = shared.and_then(|head| item.strip_prefix(head)).map_or(item.as_str(), |rest| &rest[1..]);
        lines.push(format!("  {item}"));
    }
    if count > items.len() {
        lines.push(tnf!("  and {count} more", "  and {count} more", count = count - items.len()));
    }
    lines.join("\n")
}

/// Where a conflict stands. A merge that is saved but whose sources changed
/// is not done: it stays among the open ones.
fn standing(merged: bool, stale: bool, simple: bool, file: bool) -> Status {
    if merged && stale {
        Status::Stale
    } else if merged {
        Status::Done
    } else if file {
        Status::File
    } else if simple {
        Status::Simple
    } else {
        Status::NeedsMerge
    }
}

/// Whether the patch's merge of an object (or, with no object, a file) is
/// out of date. Merges saved before changes were tracked aren't known to be.
fn is_stale(stale: &[patch::Stale], object: Option<(&str, &str)>, path: &str) -> bool {
    stale.iter().filter(|s| !s.untracked).any(|s| match (&s.object, object) {
        (Some((category, key)), Some((c, k))) => category == c && key == k,
        (None, None) => s.path.eq_ignore_ascii_case(path),
        _ => false,
    })
}

/// How many merges the badge on the Patch page counts.
fn outdated_count(stale: &[patch::Stale]) -> usize {
    stale.iter().filter(|s| !s.untracked).count()
}

/// Whether a mod (by id) has a hand in a conflict.
fn involves(a: &Analysis, item: Item, id: &str) -> bool {
    let is_it = |position: usize| a.ids.get(position).is_some_and(|m| m == id);
    match item {
        Item::Object(i) => a.report.objects.get(i).is_some_and(|c| c.definitions.iter().any(|d| is_it(d.mod_position))),
        Item::File(i) => a.report.files.get(i).is_some_and(|f| f.mods.iter().any(|&m| is_it(m))),
    }
}

/// The mod filter, unless the mod is gone from the scan.
fn surviving_filter(filter: Option<String>, ids: &[String]) -> Option<String> {
    filter.filter(|id| ids.contains(id))
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// A mod to filter the queue by, or no mod at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModChoice {
    id: Option<String>,
    name: String,
}

impl std::fmt::Display for ModChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

/// What the mod picker offers: every mod with a conflict in the queue, in
/// load order, and the filtered mod even if it has none; with "All Mods"
/// first to clear the filter. Nothing to pick between means no picker.
fn mod_choices(a: &Analysis, queue: &[Item], filter: Option<&str>) -> Vec<ModChoice> {
    let involved: BTreeSet<usize> = queue
        .iter()
        .flat_map(|&item| match item {
            Item::Object(i) => a.report.objects[i].definitions.iter().map(|d| d.mod_position).collect::<Vec<_>>(),
            Item::File(i) => a.report.files[i].mods.clone(),
        })
        .collect();
    let choices: Vec<ModChoice> = (0..a.names.len())
        .filter(|&m| involved.contains(&m) || filter.is_some_and(|id| a.ids.get(m).is_some_and(|x| x == id)))
        .map(|m| ModChoice {
            id: a.ids.get(m).cloned(),
            name: a.names[m].clone(),
        })
        .collect();
    if choices.len() <= 1 && filter.is_none() {
        return Vec::new();
    }
    std::iter::once(ModChoice {
        id: None,
        name: t!("All Mods"),
    })
    .chain(choices)
    .collect()
}

/// What a key press does on the conflicts page whatever has focus: the Alt
/// chords of the GTK app, which can't be typed into a text field by mistake,
/// plus the Ctrl keys the page has always had.
pub fn chord(key: keyboard::Key<&str>, modifiers: keyboard::Modifiers) -> Option<Message> {
    use keyboard::key::Named;
    let letter = match &key {
        keyboard::Key::Character(c) => Some(c.to_lowercase()),
        _ => None,
    };
    let letter = letter.as_deref();
    if modifiers.command() && !modifiers.alt() {
        return match letter? {
            "z" => Some(Message::Undo),
            "y" => Some(Message::UseAiAnyway),
            "s" => Some(Message::SaveMerge),
            "r" => Some(Message::Scan),
            "l" => Some(Message::View(View::Lookup)),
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
        (keyboard::Key::Named(Named::ArrowLeft), _) => Some(Message::UseVersion(Side::Left)),
        (keyboard::Key::Named(Named::ArrowRight), _) => Some(Message::UseVersion(Side::Right)),
        (keyboard::Key::Named(Named::ArrowDown), _) => Some(Message::StepChange(1)),
        (keyboard::Key::Named(Named::ArrowUp), _) => Some(Message::StepChange(-1)),
        (_, Some("t")) => Some(Message::TakeChange),
        (_, Some("m")) => Some(Message::MergeAi),
        (_, Some("e")) => Some(Message::MergeTool),
        (_, Some("z")) => Some(Message::Undo),
        (_, Some("s")) => Some(Message::SaveMerge),
        (_, Some("i")) => Some(Message::OpenIgnore),
        (_, Some("c")) => Some(Message::CopyOver),
        (_, Some("]")) => Some(Message::StepBlock(1)),
        (_, Some("[")) => Some(Message::StepBlock(-1)),
        (_, Some("a")) => Some(Message::ApplyFocused(Op::Above)),
        (_, Some("b")) => Some(Message::ApplyFocused(Op::Below)),
        (_, Some("r")) => Some(Message::ApplyFocused(Op::Replace)),
        _ => None,
    }
}

/// The key as the chords see it: `Alt+[` and `Alt+]` are found by their
/// place on the keyboard, since layouts that need AltGr for brackets never
/// report those characters.
pub fn normalized(key: &keyboard::Key, physical: keyboard::key::Physical, modifiers: keyboard::Modifiers) -> keyboard::Key {
    use keyboard::key::{Code, Physical};
    match physical {
        Physical::Code(Code::BracketLeft) if modifiers.alt() => keyboard::Key::Character("[".into()),
        Physical::Code(Code::BracketRight) if modifiers.alt() => keyboard::Key::Character("]".into()),
        _ if modifiers.alt() => key
            .to_latin(physical)
            .map_or_else(|| key.clone(), |c| keyboard::Key::Character(c.to_string().as_str().into())),
        _ => key.clone(),
    }
}

/// The single keys that work while no text field has the keyboard.
pub fn plain_key(key: keyboard::Key<&str>) -> Option<Message> {
    match key {
        keyboard::Key::Character("]") => Some(Message::StepBlock(1)),
        keyboard::Key::Character("[") => Some(Message::StepBlock(-1)),
        keyboard::Key::Character("a") => Some(Message::ApplyFocused(Op::Above)),
        keyboard::Key::Character("b") => Some(Message::ApplyFocused(Op::Below)),
        keyboard::Key::Character("r") => Some(Message::ApplyFocused(Op::Replace)),
        keyboard::Key::Character("t") => Some(Message::TakeChange),
        keyboard::Key::Character("j") => Some(Message::Step(1)),
        keyboard::Key::Character("k") => Some(Message::Step(-1)),
        _ => None,
    }
}

/// The difference whose lines in the version include `line`.
fn difference_at(diff: &Diff, line: usize) -> Option<usize> {
    diff.hunks.iter().position(|h| h.right.contains(&line))
}

/// A new buffer holding `text`, with the cursor and the first visible line
/// of `old` kept as far as the new text allows.
pub(crate) fn rebuilt(old: &code_editor::Content, text: &str) -> code_editor::Content {
    let (cursor, top) = (old.cursor(), old.scroll_top());
    let mut fresh = code_editor::Content::with_text(text);
    let line = cursor.position.line.min(fresh.line_count().saturating_sub(1));
    let column = fresh.line(line).map_or(0, |l| cursor.position.column.min(l.text.chars().count()));
    fresh.move_to(text_editor::Cursor {
        position: text_editor::Position { line, column },
        selection: None,
    });
    if let Some(top) = top {
        fresh.scroll_to_line(clamp_top(top, fresh.line_count()));
    }
    fresh
}

/// The line a pane's top maps to: the buffer can be scrolled past its end
/// until the next layout clamps it.
pub(crate) fn clamp_top(top: f32, lines: usize) -> usize {
    top.round().clamp(0.0, lines.saturating_sub(1) as f32) as usize
}

/// Height of one line in the base game's reference pane.
const BASE_ROW_HEIGHT: f32 = 20.0;

/// The line on the other side of an aligned diff that sits beside `line`:
/// the left side's when `from_left`, else the right's. A line with no
/// partner (inside an added or removed run) maps to the next line the other
/// side has, so the other pane waits at the start of the block.
pub(crate) fn counterpart(rows: &[diff::Row], from_left: bool, line: usize) -> Option<usize> {
    let mine = |r: &diff::Row| if from_left { r.left } else { r.right };
    let theirs = |r: &diff::Row| if from_left { r.right } else { r.left };
    let at = rows.iter().position(|r| mine(r) == Some(line))?;
    rows[at..]
        .iter()
        .find_map(theirs)
        .or_else(|| rows[..at].iter().rev().find_map(theirs).map(|last| last + 1))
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

/// How close to the end, in pixels, still counts as reading the latest text.
const FOLLOW_SLACK: f32 = 8.0;

/// Whether a scrollable showing `content` pixels through a `view`-pixel
/// window, `offset` pixels down, sits at its end. Content that fits does.
fn at_end(offset: f32, view: f32, content: f32) -> bool {
    offset + view + FOLLOW_SLACK >= content
}

fn reasoning_id() -> iced::widget::Id {
    iced::widget::Id::new("conflicts-reasoning")
}

/// A stable id for a version pane's scrollable, so scroll commands keep
/// finding it as the merge is edited and conflicts are selected.
fn pane_id(index: usize) -> iced::widget::Id {
    iced::widget::Id::from(format!("conflicts-pane-{index}"))
}

pub struct State {
    analysis: Option<Arc<Analysis>>,
    scanning: bool,
    /// The conflicts not ignored (and the ignored ones too, while Show
    /// Ignored is on), in the scan's order.
    queue: Vec<Item>,
    /// Every ignored conflict of the scan and what hides it.
    ignored: HashMap<Item, Why>,
    show_ignored: bool,
    /// The queue under its folder headings for the current search and mod
    /// filter; rebuilt when one of those changes, not per frame.
    groups: Vec<Group>,
    /// Every conflict of the mod filter in the groups' order, found by the
    /// search or not.
    listing: Vec<Item>,
    /// The folder (by its settings key) whose heading menu is open.
    folder_menu: Option<String>,
    labels: HashMap<Item, RowLabel>,
    /// Each listed conflict's status, kept until the queue or the patch changes.
    standing_cache: RefCell<Option<(u64, Standing)>>,
    selected: Option<Item>,
    /// A conflict was opened by hand once everything was resolved, so its
    /// panes show instead of the all-resolved screen.
    inspecting: bool,
    meme: usize,
    pub(crate) view: View,
    filter: Filter,
    search: String,
    /// Only the conflicts this mod (by id) is part of, when set.
    mod_filter: Option<String>,
    mod_picker: iced::widget::combo_box::State<ModChoice>,
    /// Whether the Done section at the bottom of the queue is open.
    done_open: bool,
    versions: Option<Arc<Versions>>,
    loading: bool,
    /// The merge being built, by line, once edited; until then it's the
    /// version the game uses.
    merged: Option<Vec<String>>,
    undo: Vec<Option<Vec<String>>>,
    compare: Compare,
    menu: Option<(MenuKind, Point)>,
    focus: Option<Block>,
    /// Keeps the version panes' vertical scroll in step.
    scroll: ScrollSync,
    /// The diff hunk Take Change works on, kept in step with `focus`.
    change: Option<Change>,
    /// While the external tool is running, its action is disabled.
    tool_running: bool,
    ignore: Option<IgnoreSheet>,
    ai: Option<Ai>,
    /// The inline scripts the last AI merge brought, once it is in the
    /// merge: saved with the object, which records them. `None` leaves what
    /// the patch records for the object as it is.
    ai_scripts: Option<Vec<ai::MergedScript>>,
    /// What `ai_scripts` was before each change, with the undo depth right
    /// after it, so Undo brings back the scripts that went with the text.
    script_history: Vec<(usize, Option<Vec<ai::MergedScript>>)>,
    /// The reasoning streamed by the current (or last) AI run.
    ai_progress: AiProgress,
    /// Whether a rejected draft's full problem list is open.
    rejection_details: bool,
    /// Whether the merge pane is being edited in place.
    editing: bool,
    /// The dedicated merge pane's live draft.
    merge_editor: code_editor::Content,
    /// The read-only versions' buffers: `TextEditor` needs a `Content` to
    /// hold the selection, even when no edits are allowed.
    source_editors: Vec<code_editor::Content>,
    /// Changed Lines Only: the read-only panes fold away their unchanged
    /// runs. Kept for the session, as in the GTK app.
    fold: bool,
    /// Ignore Spacing: lines that differ only in whitespace are the same.
    ignore_spacing: bool,
    /// The folds the player opened, as (version, first line of the run).
    opened_folds: HashSet<(usize, usize)>,
    /// What each read-only pane has folded; a pane missing here shows all.
    foldings: Vec<Folding>,
    /// The inline script sheet: the version it compares with the merge, and
    /// the script shown.
    inline_open: Option<(usize, usize)>,
    /// What the sheet is editing: the shown script's version, the name to
    /// save it under, and any AI merge running on it.
    inline_edit: Option<InlineEdit>,
    /// Bumped whenever the sheet's script changes, so an AI answer for a
    /// script no longer shown is dropped.
    inline_run: u64,
    /// The copies of an overridden image, and which one the first is
    /// compared with.
    images: Option<Arc<images::Copies>>,
    image_right: usize,
    /// The read-only pane last clicked or selected in, which Copy This Over
    /// takes from when nothing is selected.
    last_pane: Option<usize>,
    /// Diff and highlight data, cached by what it was computed from.
    panes: RefCell<HashMap<PaneKey, Arc<PaneData>>>,
    merging_simple: bool,
    /// A Merge All with AI is open or running; only one at a time.
    merge_all_busy: bool,
    lookup: String,
    ignore_rules: crate::ignore_rules_view::State,
    pub(crate) behind: crate::behind_view::State,
    order: crate::order_check_view::State,
    script: crate::script_check_view::State,
}

#[derive(Debug, Clone)]
pub enum Message {
    View(View),
    Filter(Filter),
    Search(String),
    /// A mod chosen in the queue's picker, or All Mods.
    PickMod(ModChoice),
    /// Right-clicked a read-only version pane, by source index.
    OpenMenuAt(usize, usize),
    /// Right-clicked the editable merge pane, by its dedicated pane index.
    OpenEditMenu(usize),
    /// A text action chosen from a pane's right-click menu.
    MenuCopy(usize),
    MenuCut,
    MenuPaste,
    /// What the clipboard held when Paste was chosen.
    MenuPasted(Option<String>),
    MenuSelectAll(usize),
    MenuLint,
    /// Open or close the Done section at the bottom of the queue.
    ToggleDone,
    Scan,
    Scanned(Arc<Analysis>),
    Select(Item),
    Step(isize),
    /// The next message of the all-resolved screen.
    NextMeme,
    Loaded(Arc<Versions>),
    Compare(Compare),
    /// Fold the read-only panes' unchanged runs, or show every line.
    ToggleFold,
    /// Count lines that differ only in spacing as the same, or as different.
    ToggleIgnoreSpacing,
    /// Open the inline scripts a version differs on from the merge.
    OpenInline(usize),
    InlineSelect(usize),
    InlineClose,
    /// The name to save the shown inline script under.
    InlineName(String),
    InlineAction(text_editor::Action),
    InlineMerge,
    InlineStop,
    /// The AI's answer for the inline script of that run.
    InlineMerged(u64, Result<String, String>),
    InlineSave,
    /// The copies of the selected overridden image, read.
    ImagesLoaded(Arc<images::Copies>),
    /// Compare the copy before this one with it (by index into the copies).
    ImageRight(usize),
    /// Merge All with AI over a folder's conflicts that aren't ignored; the
    /// app opens the sheet.
    MergeAll {
        title: String,
        items: Vec<Item>,
    },
    /// Merge the file alone, object by object with the AI; the app opens it.
    MergeFile(usize),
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
    /// Save the leftmost or rightmost version as the resolution.
    UseVersion(Side),
    /// Copy a read-only pane's selection, or the difference at its cursor,
    /// into the merge at the merge's cursor.
    CopyOver,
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
    /// The reasoning panel scrolled: whether it now shows the latest text.
    ReasoningScrolled(bool),
    /// Put a rejected AI draft into the merge, with the player's consent.
    UseAiAnyway,
    /// Load a rejected draft into the editor so it can be fixed in place.
    EditByHand,
    /// The dedicated merge editor changed: feed its text back into the
    /// merge review.
    MergeAction(text_editor::Action),
    /// A read-only pane's selection or scroll changed. Editing actions are
    /// dropped, so its text can be selected and copied but never changed.
    PaneAction(usize, text_editor::Action),
    /// Throw away a rejected draft and go back to the plain view.
    DiscardAiDraft,
    ToggleRejectionDetails,
    OpenIgnore,
    /// Show the ignored conflicts in the queue, or hide them again.
    ToggleShowIgnored,
    /// Show an ignored conflict again, or open the rules when one hides it.
    StopIgnoring(Item),
    /// Show the files the game will misread and the mods that couldn't be
    /// scanned; the app routes it to where they are listed.
    OpenProblems,
    /// Open or close a folder heading's actions, by the folder's settings key.
    FolderMenu(String),
    /// Ignore a whole folder by its settings key, or stop ignoring it.
    ToggleFolderIgnored(String),
    /// Take the new version of every picked version whose mod changed.
    UpdateAllPicks,
    /// Keep every outdated merge, or every one saved by an older version
    /// (`true`), as it is.
    KeepAll(bool),
    /// Remove every outdated merge, or every one saved by an older version
    /// (`true`), from the patch.
    RemoveAll(bool),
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
    OpenRuleBuilder {
        folder: Option<String>,
        position: Option<usize>,
    },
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
            ignored: HashMap::new(),
            show_ignored: false,
            groups: Vec::new(),
            listing: Vec::new(),
            folder_menu: None,
            labels: HashMap::new(),
            standing_cache: RefCell::new(None),
            selected: None,
            inspecting: false,
            meme: start_meme(
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                MEME_COUNT,
            ),
            view: View::Queue,
            filter: Filter::All,
            search: String::new(),
            mod_filter: None,
            mod_picker: iced::widget::combo_box::State::new(Vec::new()),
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
            ai_scripts: None,
            script_history: Vec::new(),
            ai_progress: AiProgress::default(),
            rejection_details: false,
            editing: false,
            merge_editor: code_editor::Content::new(),
            source_editors: Vec::new(),
            fold: false,
            ignore_spacing: false,
            opened_folds: HashSet::new(),
            foldings: Vec::new(),
            inline_open: None,
            inline_edit: None,
            inline_run: 0,
            images: None,
            image_right: 0,
            last_pane: None,
            panes: RefCell::new(HashMap::new()),
            merging_simple: false,
            merge_all_busy: false,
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
        self.ignore.is_some() || self.inline_open.is_some() || self.ignore_rules.has_sheet() || self.behind.has_sheet()
    }

    /// Whether the current view has a field the keyboard is typing in, so
    /// the app's shortcuts stay out of the way.
    pub fn takes_text_input(&self) -> bool {
        self.editing || matches!(self.view, View::Behind | View::Script) || self.ignore_rules.takes_text_input()
    }

    /// Whether a key's action applies now. The chords work while typing in the
    /// merge, but not behind a tool's page, where they would act on a
    /// conflict out of sight; rescanning and looking up work anywhere. With
    /// `typing`, the merge draft is the only text field a chord may use.
    pub fn accepts(&self, message: &Message, typing: bool) -> bool {
        let free = !typing || self.editing;
        match message {
            Message::Scan | Message::View(_) => free,
            _ => free && self.view == View::Queue,
        }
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
                self.folder_menu = None;
                self.regroup();
                Task::none()
            }
            Message::PickMod(choice) => self.filter_to_mod(library, choice.id),
            Message::ToggleDone => {
                self.done_open = !self.done_open;
                Task::none()
            }
            Message::Scan => self.scan(library),
            Message::Scanned(analysis) => {
                self.scanning = false;
                library.analysis = Some(analysis.clone());
                library.check_stale();
                self.mod_filter = surviving_filter(self.mod_filter.take(), &analysis.ids);
                self.labels = describe(&analysis);
                self.folder_menu = None;
                self.analysis = Some(analysis);
                self.rebuild(library);
                self.behind.reset();
                self.order.reset();
                self.script.reset();
                let keep = self.selected.filter(|&s| self.queue.contains(&s) && self.in_scope(s));
                self.selected = None;
                self.inspecting = false;
                let select = match keep.or_else(|| self.first_open(library)) {
                    Some(item) => self.select(library, item),
                    None => Task::none(),
                };
                Task::batch([select, self.load_tool(library)])
            }
            Message::Select(item) => {
                self.view = View::Queue;
                self.inspecting = self.all_resolved(library);
                self.select(library, item)
            }
            Message::NextMeme => {
                self.meme = next_meme(self.meme, MEME_COUNT);
                Task::none()
            }
            Message::Step(by) => {
                self.inspecting = self.all_resolved(library);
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
                            self.merged = library
                                .patch
                                .as_ref()
                                .and_then(|p| p.get(&c.category, &c.key))
                                .map(|m| m.script.lines().map(str::to_owned).collect());
                        }
                        (Item::File(i), Some(a)) => {
                            let path = &a.report.files[i].path;
                            self.merged = library
                                .patch
                                .as_ref()
                                .filter(|p| p.get_file(path).is_some())
                                .and_then(|p| p.read_file(path).ok())
                                .map(|t| t.lines().map(str::to_owned).collect());
                        }
                        _ => {}
                    }
                    // Every source gets its own read-only pane. The separate
                    // merge pane starts from the game's copy or the saved merge.
                    self.source_editors = versions.sources.iter().map(|s| code_editor::Content::with_text(&s.text)).collect();
                    self.foldings.clear();
                    self.opened_folds.clear();
                    self.close_inline();
                    self.versions = Some(versions);
                    self.editing = true;
                    self.merge_editor = code_editor::Content::with_text(&self.merge_lines().join("\n"));
                    self.refocus();
                }
                Task::none()
            }
            Message::Compare(c) => {
                self.compare = c;
                // Panes may come and go (the base game's), so their indices change.
                self.scroll.reset();
                self.refresh_folds();
                Task::none()
            }
            Message::ToggleFold => {
                self.fold = !self.fold;
                self.opened_folds.clear();
                self.refresh_folds();
                Task::none()
            }
            Message::ToggleIgnoreSpacing => {
                self.ignore_spacing = !self.ignore_spacing;
                // The blocks and differences are found again, so what was
                // pointed at may no longer be there.
                self.focus = None;
                self.change = None;
                self.refocus();
                Task::none()
            }
            Message::OpenInline(n) => {
                if self
                    .versions
                    .as_ref()
                    .is_some_and(|v| v.inline.get(n).is_some_and(|scripts| !scripts.is_empty()))
                {
                    self.show_inline(n, 0);
                }
                Task::none()
            }
            Message::ImagesLoaded(copies) => {
                if Some(&copies.path) == self.selected_file_path().as_ref() {
                    self.image_right = copies.copies.len().saturating_sub(1);
                    self.images = Some(copies);
                }
                Task::none()
            }
            Message::ImageRight(at) => {
                if self.images.as_ref().is_some_and(|copies| (1..copies.copies.len()).contains(&at)) {
                    self.image_right = at;
                }
                Task::none()
            }
            Message::InlineSelect(at) => {
                if let (Some((n, _)), Some(v)) = (self.inline_open, &self.versions)
                    && at < v.inline.get(n).map_or(0, Vec::len)
                {
                    self.show_inline(n, at);
                }
                Task::none()
            }
            Message::InlineClose => {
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
                let (Some((n, at)), Some(versions)) = (self.inline_open, &self.versions) else {
                    return (Task::none(), None);
                };
                let Some(c) = versions.inline.get(n).and_then(|scripts| scripts.get(at)) else {
                    return (Task::none(), None);
                };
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
            Message::OpenMenuAt(n, line) => {
                // The block at (or nearest to) the right-clicked line.
                let line = self.version_line(n, line);
                return match block_at_line(&self.pane_data_for(n), line) {
                    Some(block) => (self.open_block_menu(block), None),
                    None => {
                        self.menu = Some((MenuKind::Text(n), Point::ORIGIN));
                        (Task::none(), None)
                    }
                };
            }
            Message::OpenEditMenu(n) => {
                self.menu = Some((MenuKind::Text(n), Point::ORIGIN));
                Task::none()
            }
            Message::MenuCopy(n) => {
                self.menu = None;
                match self.selected_text(n) {
                    Some(selection) => iced::clipboard::write(selection),
                    None => Task::none(),
                }
            }
            Message::MenuCut => {
                self.menu = None;
                self.cut_selection()
            }
            Message::MenuPaste => {
                self.menu = None;
                iced::clipboard::read().map(Message::MenuPasted)
            }
            Message::MenuPasted(text) => {
                self.paste_text(text);
                Task::none()
            }
            Message::MenuSelectAll(n) => {
                self.menu = None;
                if n == self.editable_pane() {
                    self.merge_editor.perform(text_editor::Action::SelectAll);
                } else if let Some(editor) = self.source_editors.get_mut(n) {
                    editor.perform(text_editor::Action::SelectAll);
                }
                Task::none()
            }
            Message::MenuLint => {
                self.menu = None;
                notice = self.lint_merge();
                Task::none()
            }
            Message::MergeAll { .. } => Task::none(),
            // The app opens the file merge; the queue only offers it.
            Message::MergeFile(_) => Task::none(),
            Message::CloseMenu => {
                self.menu = None;
                Task::none()
            }
            Message::Scrolled(pane, offset) => {
                // Only the base game's reference pane is still a
                // `scrollable`; the version panes scroll their own buffers.
                let panes = self.versions.as_ref().map_or(0, |v| {
                    let has_base = usize::from(self.compare == Compare::Base && v.vanilla.is_some());
                    v.sources.len() + usize::from(!v.sources.is_empty()) + has_base
                });
                Task::batch(
                    self.scroll
                        .sync(pane, offset, panes)
                        .into_iter()
                        .map(|other| iced::widget::operation::scroll_to(pane_id(other), iced::widget::operation::AbsoluteOffset { x: None, y: Some(offset) })),
                )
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
                    Some(
                        blocks[match at {
                            Some(at) => (at as isize + by).rem_euclid(blocks.len() as isize) as usize,
                            None if by < 0 => blocks.len() - 1,
                            None => 0,
                        }],
                    )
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
                    Some(
                        changes[match at {
                            Some(at) => (at as isize + by).rem_euclid(changes.len() as isize) as usize,
                            None if by < 0 => changes.len() - 1,
                            None => 0,
                        }],
                    )
                };
                // Keep Add Above/Below/Replace pointed at the same difference.
                self.focus = self.change.and_then(|c| self.block_from_change(c));
                self.scroll_to_change()
            }
            Message::TakeChange => {
                if let (Some(change), Some(v)) = (self.change, self.versions.as_ref()) {
                    let merge = self.merge_lines().join("\n");
                    if let Some(source) = v.sources.get(change.version)
                        && let Some(taken) = take_change(&merge, &source.text, change.hunk, self.ignore_spacing)
                    {
                        self.set_merged(&taken, true);
                    }
                }
                Task::none()
            }
            Message::UseVersion(side) => {
                if self.draft_edited() {
                    return (
                        Task::none(),
                        Some((t!("Your draft has unsaved edits — save or reset them first, or use the button"), true)),
                    );
                }
                let last = self.versions.as_ref().map_or(0, |v| v.sources.len().saturating_sub(1));
                return self.update(library, Message::Keep(if side == Side::Left { 0 } else { last }));
            }
            Message::CopyOver => {
                let pane = self.editable_pane();
                let mut done = None;
                let task = self.act_on_pane(pane, |state| done = Some(state.copy_over()));
                notice = done.flatten();
                task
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
                    while let Some((at, _)) = self.script_history.last()
                        && *at > self.undo.len()
                    {
                        if let Some((_, before)) = self.script_history.pop() {
                            self.ai_scripts = before;
                        }
                    }
                    self.refocus();
                    self.sync_editor();
                }
                Task::none()
            }
            Message::Reset => {
                self.undo.push(self.merged.take());
                self.set_ai_scripts(None);
                self.refocus();
                self.sync_editor();
                Task::none()
            }
            Message::SaveMerge => {
                if matches!(self.ai, Some(Ai::Rejected { .. })) {
                    notice = Some((t!("This result failed validation. Use It Anyway to save it, or fix it by hand."), true));
                    return (Task::none(), notice);
                }
                let (Some(versions), Some(item)) = (self.versions.clone(), self.selected) else {
                    return (Task::none(), None);
                };
                let Some(analysis) = self.analysis.clone() else { return (Task::none(), None) };
                let text = self.merge_lines().join("\n");
                let saved = match item {
                    Item::Object(i) => {
                        let c = &analysis.report.objects[i];
                        drukhal_core::merge_dialog::validate(&c.category, &c.key, &text).and_then(|script| match &self.ai_scripts {
                            Some(scripts) => library.save_merge_with_scripts(&c.category, &c.key, &script, versions.prints.clone(), scripts),
                            None => library.save_merge(&c.category, &c.key, &script, versions.prints.clone()),
                        })
                    }
                    Item::File(i) => {
                        let path = &analysis.report.files[i].path;
                        // A confirmed AI draft may lack a mod's additions;
                        // the player chose it. Still check syntax and shape.
                        let sources: &[Source] = if matches!(self.ai, Some(Ai::Overridden { .. })) {
                            &[]
                        } else {
                            &versions.sources
                        };
                        let checked = drukhal_core::merge::validate::validate_file(path, &text, versions.vanilla.as_ref(), sources, None);
                        match manual_file_check(&checked) {
                            Err(problems) => Err(problems),
                            Ok(left_out) => library
                                .save_file_merge(path, format!("{}\n", text.trim_end()).as_bytes(), versions.prints.clone())
                                .map(|message| match left_out {
                                    Some(note) => format!("{message}. {note}"),
                                    None => message,
                                }),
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
                let (Some(versions), Some(Item::Object(i))) = (self.versions.clone(), self.selected) else {
                    return (Task::none(), None);
                };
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
                let (Some(analysis), Some(Item::File(i))) = (self.analysis.clone(), self.selected) else {
                    return (Task::none(), None);
                };
                let f = &analysis.report.files[i];
                let mods: Vec<patch::SourceMod> = f
                    .mods
                    .iter()
                    .filter_map(|&m| Some((analysis.ids[m].clone(), analysis.names[m].clone(), analysis.roots[m].clone()?)))
                    .collect();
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
                                    self.set_ai_scripts(Some(draft.scripts));
                                    self.ai = Some(Ai::Notes(draft.notes));
                                }
                                // Don't put a rejected answer in the
                                // editor: it needs an explicit choice.
                                Some(rejection) => {
                                    self.rejection_details = false;
                                    self.ai = Some(Ai::Rejected {
                                        script: draft.script,
                                        notes: draft.notes,
                                        scripts: draft.scripts,
                                        rejection,
                                    });
                                }
                            },
                            Err(e) => self.ai = Some(Ai::Failed(if e == "Cancelled" { t!("AI merge stopped") } else { e })),
                        }
                    }
                }
                Task::none()
            }
            Message::AiStream(item, run, progress) => {
                if run == self.ai_progress.run && Some(item) == self.selected {
                    self.ai_progress.push(progress);
                    if self.ai_progress.thinking.len() > 200_000 {
                        let mut text = std::mem::take(&mut self.ai_progress.thinking);
                        let from = text.len() - 100_000;
                        let at = (from..).find(|&i| text.is_char_boundary(i)).unwrap_or(from);
                        self.ai_progress.thinking = text.split_off(at);
                    }
                    if self.ai_progress.expanded && !self.ai_progress.detached {
                        return (iced::widget::operation::snap_to_end(reasoning_id()), None);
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
                self.ai_progress.detached = false;
                if self.ai_progress.expanded {
                    iced::widget::operation::snap_to_end(reasoning_id())
                } else {
                    Task::none()
                }
            }
            Message::ReasoningScrolled(at_end) => {
                self.ai_progress.detached = !at_end;
                Task::none()
            }
            Message::UseAiAnyway => {
                if let Some(Ai::Rejected {
                    script, scripts, rejection, ..
                }) = self.ai.clone()
                {
                    self.set_merged(&script, true);
                    self.set_ai_scripts(Some(scripts));
                    self.ai = Some(Ai::Overridden { problem: rejection.reason() });
                }
                Task::none()
            }
            Message::EditByHand => {
                // A rejected draft isn't in the merge yet; load it so the
                // player can fix it where it is and then save normally.
                if let Some(Ai::Rejected { script, notes, scripts, .. }) = self.ai.clone() {
                    self.undo.push(self.merged.clone());
                    self.merged = Some(edited_merge_lines(&script));
                    self.set_ai_scripts(Some(scripts));
                    self.ai = Some(Ai::Notes(notes));
                    notice = Some((t!("The rejected draft is in the editor. Fix it, then save it."), false));
                }
                self.editing = true;
                self.merge_editor = code_editor::Content::with_text(&self.merge_lines().join("\n"));
                self.refocus();
                Task::none()
            }
            Message::MergeAction(action) => {
                let pane = self.editable_pane();
                self.act_on_pane(pane, |state| state.perform_merge(action))
            }
            Message::PaneAction(n, action) => {
                // Copy, select and move are fine; edits are not. iced's
                // `TextEditor` publishes edits as actions instead of changing
                // the buffer itself, so dropping them here keeps this pane
                // read-only while selection and Ctrl+C still work.
                if action.is_edit() || n == self.editable_pane() {
                    return (Task::none(), None);
                }
                self.last_pane = Some(n);
                let clicked = matches!(action, text_editor::Action::Click(_));
                self.act_on_pane(n, |state| {
                    let Some(editor) = state.source_editors.get_mut(n) else { return };
                    editor.perform(action);
                    if clicked {
                        state.open_fold_at_cursor(n);
                    }
                })
            }
            Message::ToggleRejectionDetails => {
                self.rejection_details = !self.rejection_details;
                Task::none()
            }
            Message::DiscardAiDraft => {
                if matches!(self.ai, Some(Ai::Rejected { .. })) {
                    self.ai = None;
                }
                Task::none()
            }
            Message::OpenIgnore => {
                if let Some(item) = self.selected.filter(|item| self.ignored.contains_key(item)) {
                    return self.update(library, Message::StopIgnoring(item));
                }
                self.open_ignore(library);
                Task::none()
            }
            Message::ToggleShowIgnored => {
                self.show_ignored = !self.show_ignored;
                self.rebuild_advancing(library)
            }
            Message::StopIgnoring(item) => match self.ignored.get(&item).copied().map(stop_ignoring) {
                Some(StopIgnoring::EditRules) => return self.update(library, Message::OpenRules),
                Some(StopIgnoring::UseFolderHeading) => {
                    notice = Some((t!("Its whole folder is ignored. Use Stop Ignoring Folder on the folder's heading."), true));
                    Task::none()
                }
                Some(StopIgnoring::RemoveKey) => {
                    if let Some(key) = self.ignore_key(item) {
                        if let Err(e) = library.unignore(Some(&key), None) {
                            notice = Some((e, true));
                        }
                        self.rebuild(library);
                    }
                    Task::none()
                }
                None => Task::none(),
            },
            Message::FolderMenu(key) => {
                self.folder_menu = if self.folder_menu.as_ref() == Some(&key) { None } else { Some(key) };
                Task::none()
            }
            Message::ToggleFolderIgnored(key) => {
                self.folder_menu = None;
                let result = if library.settings.ignored.contains(&key) {
                    library.unignore(Some(&key), None)
                } else {
                    library.ignore(Some(key), None)
                };
                if let Err(e) = result {
                    notice = Some((e, true));
                }
                self.rebuild_advancing(library)
            }
            Message::UpdateAllPicks => {
                notice = Some(match library.update_picks(None) {
                    Ok(done) => (done, false),
                    Err(e) => (e, true),
                });
                Task::none()
            }
            Message::KeepAll(untracked) => {
                notice = Some(self.keep_all(library, untracked));
                Task::none()
            }
            Message::RemoveAll(untracked) => {
                let merges = library.still_outdated(untracked);
                notice = Some(match library.remove_merges(&merges) {
                    Ok(done) => (done, false),
                    Err(e) => (e, true),
                });
                Task::none()
            }
            Message::OpenProblems => Task::none(),
            Message::OpenRules => {
                if let Some(a) = self.analysis.as_deref() {
                    self.ignore_rules.open_editor(library, a);
                }
                Task::none()
            }
            Message::OpenRuleBuilder { folder, position } => {
                self.folder_menu = None;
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
                    return (Task::batch([task.map(Message::IgnoreRules), self.reselect(library)]), notice);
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
                    return (self.rebuild_advancing(library), notice);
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
                self.close_inline();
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
                    notice = Some((
                        tnf!(
                            "Merged {count} simple conflict into the patch",
                            "Merged {count} simple conflicts into the patch",
                            count = saved
                        ),
                        false,
                    ));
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
                        self.mod_filter = None;
                        self.search.clear();
                        self.regroup();
                        if !self.queue.contains(&item) {
                            notice = Some((t!("This conflict is ignored; it's shown anyway"), false));
                        }
                        self.select(library, item)
                    }
                    None => {
                        notice = Some((
                            t!("Its mods don't conflict over it any more. Remove it from the patch, or enable them and rescan."),
                            true,
                        ));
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
                Err(_) => Message::Scanned(Arc::new(Analysis {
                    revision: 0,
                    names: Vec::new(),
                    ids: Vec::new(),
                    roots: Vec::new(),
                    report: Default::default(),
                    simple: Default::default(),
                    depends_on: Vec::new(),
                    seconds: 0.0,
                })),
            },
        )
    }

    /// The conflicts the settings don't hide, again.
    fn rebuild(&mut self, library: &Library) {
        let Some(a) = &self.analysis else { return };
        let rules = Rules::parse(&library.settings.ignore_rules);
        let ignores = Ignores {
            keys: &library.settings.ignored,
            rules: &rules,
            names: &a.names,
            dependencies: (!library.settings.show_dependency_conflicts).then_some(&a.depends_on[..]),
        };
        self.ignored = ignored_items(a, &ignores);
        *self.standing_cache.borrow_mut() = None;
        let listed = |item: &Item| self.show_ignored || !self.ignored.contains_key(item);
        self.queue = (0..a.report.objects.len())
            .map(Item::Object)
            .chain((0..a.report.files.len()).map(Item::File))
            .filter(listed)
            .collect();
        self.refresh_picker();
        self.regroup();
    }

    /// Groups the queue by folder for the current search and mod filter.
    fn regroup(&mut self) {
        let Some(a) = self.analysis.clone() else {
            self.groups.clear();
            self.listing.clear();
            return;
        };
        let query = self.search.trim().to_lowercase();
        // Each conflict with whether the search finds it.
        let mut objects: BTreeMap<&str, Vec<(Item, bool)>> = BTreeMap::new();
        let mut files: BTreeMap<&str, Vec<(Item, bool)>> = BTreeMap::new();
        for &item in &self.queue {
            if !self.in_scope(item) {
                continue;
            }
            let found = matches_search(&a, item, &query);
            match item {
                Item::Object(i) => objects.entry(a.report.objects[i].category.as_str()).or_default().push((item, found)),
                Item::File(i) => files.entry(scan::file_folder(&a.report.files[i].path)).or_default().push((item, found)),
            }
        }
        self.listing = objects.values().chain(files.values()).flatten().map(|&(item, _)| item).collect();
        let found = |items: Vec<(Item, bool)>| items.into_iter().filter_map(|(item, found)| found.then_some(item)).collect::<Vec<_>>();
        let objects = objects.into_iter().map(|(category, items)| Group {
            title: category.to_owned(),
            key: scan::objects_folder_key(category),
            folder: Some(category.to_owned()),
            items: found(items),
        });
        let files = files.into_iter().map(|(folder, items)| Group {
            title: if folder.is_empty() {
                t!("Overridden Files")
            } else {
                tf!("Overridden Files · {folder}", folder = folder)
            },
            key: scan::files_folder_key(folder),
            folder: (!folder.is_empty()).then(|| folder.to_owned()),
            items: found(items),
        });
        self.groups = objects.chain(files).filter(|group| !group.items.is_empty()).collect();
    }

    /// After the queue changed: keeps the selection if it is still listed,
    /// or moves to the first open conflict.
    fn reselect(&mut self, library: &Library) -> Task<Message> {
        if self.selected.is_some_and(|s| !self.queue.contains(&s)) {
            self.selected = None;
            if let Some(next) = self.first_open(library) {
                return self.select(library, next);
            }
        }
        Task::none()
    }

    /// After the queue changed because of an ignore: rebuilds it, and when the
    /// selected conflict left it, moves to the next open one after it in the
    /// order drawn.
    fn rebuild_advancing(&mut self, library: &Library) -> Task<Message> {
        let before = self.listing.clone();
        let selected = self.selected;
        self.rebuild(library);
        let Some(gone) = selected.filter(|s| !self.queue.contains(s)) else {
            return Task::none();
        };
        let at = before.iter().position(|&i| i == gone).map_or(0, |at| at + 1);
        let next = before
            .iter()
            .cycle()
            .skip(at)
            .take(before.len())
            .copied()
            .find(|i| self.queue.contains(i) && self.status(library, *i).is_open());
        match next {
            Some(next) => {
                self.selected = None;
                self.select(library, next)
            }
            None => self.reselect(library),
        }
    }

    /// The settings key that ignores `item` by itself.
    fn ignore_key(&self, item: Item) -> Option<String> {
        let a = self.analysis.as_deref()?;
        Some(match item {
            Item::Object(i) => scan::object_key(&a.report.objects[i].category, &a.report.objects[i].key),
            Item::File(i) => scan::file_key(&a.report.files[i].path),
        })
    }

    fn refresh_picker(&mut self) {
        if let Some(a) = &self.analysis {
            self.mod_picker = iced::widget::combo_box::State::new(mod_choices(a, &self.queue, self.mod_filter.as_deref()));
        }
    }

    /// Shows only the conflicts of one mod (by id), or all of them again,
    /// and moves to the first of those still open.
    pub fn filter_to_mod(&mut self, library: &Library, id: Option<String>) -> Task<Message> {
        self.mod_filter = id;
        self.view = View::Queue;
        self.filter = Filter::All;
        self.search.clear();
        self.refresh_picker();
        self.regroup();
        if self.selected.is_some_and(|s| self.in_scope(s)) {
            return Task::none();
        }
        match self.first_open(library) {
            Some(item) if self.in_scope(item) => self.select(library, item),
            _ => Task::none(),
        }
    }

    fn status(&self, library: &Library, item: Item) -> Status {
        let Some(a) = &self.analysis else { return Status::NeedsMerge };
        if self.ignored.contains_key(&item) {
            return Status::Ignored;
        }
        match item {
            Item::Object(i) => {
                let c = &a.report.objects[i];
                let merged = library.merged(&c.category, &c.key);
                let stale = merged && is_stale(&library.stale, Some((&c.category, &c.key)), "");
                standing(merged, stale, a.simple.contains_key(&i), false)
            }
            Item::File(i) => {
                let path = &a.report.files[i].path;
                let merged = library.merged_file(path);
                standing(merged, merged && is_stale(&library.stale, None, path), false, true)
            }
        }
    }

    /// Every listed conflict's status at once, for drawing the queue: the
    /// outdated merges are looked up in sets rather than by a scan of the
    /// list for each conflict.
    ///
    /// Computed once per change of the patch's merges or outdated list (and
    /// of the queue, which clears it), however many times a frame asks.
    fn standings(&self, library: &Library) -> Standing {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        if let Some(patch) = &library.patch {
            patch.merges().iter().for_each(|m| (&m.category, &m.key).hash(&mut hasher));
            patch.files().iter().for_each(|f| f.path.hash(&mut hasher));
        }
        for s in library.stale.iter().filter(|s| !s.untracked) {
            (&s.object, &s.path).hash(&mut hasher);
        }
        let key = hasher.finish();
        if let Some((cached, standing)) = &*self.standing_cache.borrow()
            && *cached == key
        {
            return standing.clone();
        }
        let standing = Rc::new(self.compute_standings(library));
        *self.standing_cache.borrow_mut() = Some((key, standing.clone()));
        standing
    }

    fn compute_standings(&self, library: &Library) -> HashMap<Item, Status> {
        let Some(a) = &self.analysis else { return HashMap::new() };
        let outdated = library.stale.iter().filter(|s| !s.untracked);
        let objects: BTreeSet<(&str, &str)> = outdated
            .clone()
            .filter_map(|s| s.object.as_ref().map(|(category, key)| (category.as_str(), key.as_str())))
            .collect();
        let files: BTreeSet<String> = outdated.filter(|s| s.object.is_none()).map(|s| s.path.to_ascii_lowercase()).collect();
        self.queue
            .iter()
            .map(|&item| {
                let status = if self.ignored.contains_key(&item) {
                    Status::Ignored
                } else {
                    match item {
                        Item::Object(i) => {
                            let c = &a.report.objects[i];
                            let merged = library.merged(&c.category, &c.key);
                            standing(
                                merged,
                                merged && objects.contains(&(c.category.as_str(), c.key.as_str())),
                                a.simple.contains_key(&i),
                                false,
                            )
                        }
                        Item::File(i) => {
                            let path = &a.report.files[i].path;
                            let merged = library.merged_file(path);
                            standing(merged, merged && files.contains(&path.to_ascii_lowercase()), false, true)
                        }
                    }
                };
                (item, status)
            })
            .collect()
    }

    /// Whether the conflict involves the mod picked in the queue's filter.
    fn in_scope(&self, item: Item) -> bool {
        match (&self.analysis, &self.mod_filter) {
            (Some(a), Some(id)) => involves(a, item, id),
            _ => true,
        }
    }

    /// The queue as filtered and searched, in the order it is drawn: the
    /// open conflicts folder by folder, then the Done ones.
    fn shown_by(&self, status: &dyn Fn(Item) -> Status) -> Vec<Item> {
        let (sections, done) = self.sections_by(status);
        sections.into_iter().flat_map(|(_, items)| items).chain(done).collect()
    }

    /// The groups' open conflicts, by group index and without the empty
    /// groups, and the Done conflicts of all of them.
    fn sections_by(&self, status: &dyn Fn(Item) -> Status) -> (Vec<(usize, Vec<Item>)>, Vec<Item>) {
        let mut sections = Vec::new();
        let mut done = Vec::new();
        for (at, group) in self.groups.iter().enumerate() {
            let mut open = Vec::new();
            for &item in &group.items {
                let status = status(item);
                let by_filter = match self.filter {
                    Filter::All => true,
                    Filter::NeedsMerge => matches!(status, Status::NeedsMerge | Status::Stale),
                    Filter::Simple => status == Status::Simple,
                    Filter::Files => matches!(item, Item::File(_)),
                    Filter::Done => status == Status::Done,
                };
                if !by_filter {
                    continue;
                }
                if status == Status::Done { done.push(item) } else { open.push(item) }
            }
            if !open.is_empty() {
                sections.push((at, open));
            }
        }
        (sections, done)
    }

    /// How many conflicts of the mod filter wait to be merged or are done,
    /// as `(all, done)`; ignored ones count for neither.
    fn progress(&self, standing: &HashMap<Item, Status>) -> (usize, usize) {
        self.queue
            .iter()
            .filter(|&&item| self.in_scope(item))
            .filter_map(|item| standing.get(item))
            .filter(|&&status| status != Status::Ignored)
            .fold((0, 0), |(all, done), &status| (all + 1, done + usize::from(status == Status::Done)))
    }

    fn all_resolved(&self, library: &Library) -> bool {
        let (total, done) = self.progress(&self.standings(library));
        total > 0 && done == total
    }

    /// Whether the all-resolved screen replaces the conflict's panes.
    fn celebrating(&self, library: &Library) -> bool {
        let (total, done) = self.progress(&self.standings(library));
        self.analysis.is_some() && self.view == View::Queue && celebrates(total, done, self.inspecting)
    }

    /// Ticks that rotate the all-resolved screen's message, only while it shows.
    pub fn subscription(&self, library: &Library) -> iced::Subscription<Message> {
        if self.celebrating(library) {
            iced::time::every(MEME_INTERVAL).map(|_| Message::NextMeme)
        } else {
            iced::Subscription::none()
        }
    }

    /// Whether the Done rows are on screen.
    fn done_expanded(&self) -> bool {
        self.filter == Filter::Done || self.done_open
    }

    /// What the keyboard can step through: the rows actually drawn.
    fn visible(&self, library: &Library) -> Vec<Item> {
        let standing = self.standings(library);
        let status = |item: Item| standing.get(&item).copied().unwrap_or(Status::NeedsMerge);
        let shown = self.shown_by(&status);
        if self.done_expanded() {
            shown
        } else {
            shown.into_iter().filter(|&item| status(item) != Status::Done).collect()
        }
    }

    fn first_open(&self, library: &Library) -> Option<Item> {
        self.first_open_by(&|item| self.status(library, item))
    }

    fn first_open_by(&self, status: &dyn Fn(Item) -> Status) -> Option<Item> {
        self.listing
            .iter()
            .copied()
            .find(|&i| status(i).is_open())
            .or_else(|| self.listing.first().copied())
    }

    /// After resolving one: the next conflict not done yet. One whose merge
    /// is out of date still counts as open.
    fn next_open(&mut self, library: &Library) -> Task<Message> {
        self.inspecting = false;
        match self.next_open_by(&|item| self.status(library, item)) {
            Some(item) => self.select(library, item),
            None => Task::none(),
        }
    }

    fn next_open_by(&self, status: &dyn Fn(Item) -> Status) -> Option<Item> {
        let start = self.selected.and_then(|s| self.listing.iter().position(|&i| i == s)).map_or(0, |p| p + 1);
        let n = self.listing.len();
        (0..n).map(|k| self.listing[(start + k) % n.max(1)]).find(|&i| status(i).is_open())
    }

    fn select(&mut self, library: &Library, item: Item) -> Task<Message> {
        if self.selected == Some(item) && (self.versions.is_some() || self.loading) {
            return Task::none();
        }
        self.selected = Some(item);
        self.versions = None;
        self.merged = None;
        self.undo.clear();
        self.script_history.clear();
        self.menu = None;
        self.focus = None;
        self.scroll.reset();
        self.change = None;
        self.tool_running = false;
        self.ai = None;
        self.ai_scripts = None;
        // An in-flight stream belongs to the old conflict: stop listening.
        let run = self.ai_progress.run.wrapping_add(1);
        self.ai_progress = AiProgress { run, ..AiProgress::default() };
        self.editing = false;
        self.merge_editor = code_editor::Content::new();
        self.source_editors.clear();
        self.foldings.clear();
        self.opened_folds.clear();
        self.close_inline();
        self.images = None;
        self.image_right = 0;
        let Some(a) = self.analysis.clone() else { return Task::none() };
        if let Item::File(i) = item
            && !drukhal_core::merge::file_merge::mergeable(&a.report.files[i].path)
        {
            // Not text the editor can merge (images, sounds…): keep one copy.
            self.loading = false;
            let path = a.report.files[i].path.clone();
            if !images::is_image(&path) {
                return Task::none();
            }
            let mods: Vec<(String, usize, Option<PathBuf>)> = a.report.files[i].mods.iter().map(|&m| (a.names[m].clone(), m, a.roots[m].clone())).collect();
            let game_dir = library.game_dir();
            let unread = images::Copies {
                path: path.clone(),
                copies: Vec::new(),
            };
            return Task::perform(
                async move { tokio::task::spawn_blocking(move || images::load(&path, game_dir.as_deref(), mods)).await },
                move |copies| Message::ImagesLoaded(Arc::new(copies.unwrap_or_else(|_| unread.clone()))),
            );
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
                Err(_) => Message::Loaded(Arc::new(Versions {
                    item,
                    vanilla: None,
                    sources: Vec::new(),
                    positions: Vec::new(),
                    prints: Vec::new(),
                    missing: Vec::new(),
                    winner: None,
                    inline: Vec::new(),
                })),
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

    /// Keeps the editor's buffer in step with changes made outside it. The
    /// view and the cursor stay where they were.
    fn sync_editor(&mut self) {
        if self.editing {
            self.merge_editor = rebuilt(&self.merge_editor, &self.merge_lines().join("\n"));
        }
    }

    /// Copies what the left panes offer into the merge: the selection of the
    /// pane last used (else any pane's), else the highlighted difference, else
    /// the difference at that pane's cursor. A difference goes in as whole
    /// lines above the merge cursor's line; a selection goes in at the cursor.
    fn copy_over(&mut self) -> Notice {
        let nothing = || Some((t!("Select text, or put the cursor in a difference, in a version on the left first"), false));
        let Some(v) = self.versions.clone().filter(|_| self.editing) else {
            return nothing();
        };
        let editable = self.editable_pane();
        let mut panes: Vec<usize> = (0..v.sources.len()).filter(|&n| n != editable).collect();
        if let Some(last) = self.last_pane.filter(|n| panes.contains(n)) {
            panes.retain(|&n| n != last);
            panes.insert(0, last);
        }
        let selected = panes.iter().find_map(|&n| self.selected_text(n).filter(|s| !s.is_empty()));
        let (text, whole_lines) = match selected {
            Some(text) => (text, false),
            None => {
                let lines_of = |n: usize, hunk: usize| {
                    let right = self.pane_data_for(n).diff.hunks.get(hunk)?.right.clone();
                    let lines: Vec<&str> = v.sources.get(n)?.text.lines().skip(right.start).take(right.len()).collect();
                    (!lines.is_empty()).then(|| lines.join("\n"))
                };
                let at_cursor = panes.first().and_then(|&n| {
                    let line = self.version_line(n, self.source_editors.get(n)?.cursor().position.line);
                    let hunk = difference_at(&self.pane_data_for(n).diff, line)?;
                    lines_of(n, hunk)
                });
                match self.change.and_then(|c| lines_of(c.version, c.hunk)).or(at_cursor) {
                    Some(text) => (text, true),
                    None => return nothing(),
                }
            }
        };
        self.undo.push(self.merged.clone());
        if whole_lines {
            self.perform_merge(text_editor::Action::Move(text_editor::Motion::Home));
            self.perform_merge(text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(format!("{text}\n")))));
        } else {
            self.perform_merge(text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(text))));
        }
        None
    }

    /// Whether the draft holds edits beyond the version the game uses.
    fn draft_edited(&self) -> bool {
        let Some(merged) = &self.merged else { return false };
        let winner: Vec<String> = self
            .versions
            .as_ref()
            .and_then(|v| v.winner.and_then(|(w, _)| v.sources.get(w)))
            .map(|s| s.text.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        *merged != winner
    }

    /// The lines of pane `n` the selected difference lights. A read-only pane
    /// lights only when the difference is its own; the draft shows the lines
    /// the difference would replace, whichever version it comes from.
    fn lit_lines(&self, n: usize) -> Range<usize> {
        let Some(change) = self.change else { return 0..0 };
        if n == self.editable_pane() {
            self.pane_data_for(change.version).diff.hunks.get(change.hunk).map_or(0..0, |h| h.left.clone())
        } else if change.version == n {
            self.pane_data_for(n).diff.hunks.get(change.hunk).map_or(0..0, |h| h.right.clone())
        } else {
            0..0
        }
    }

    /// The selected object's merge so far.
    fn merge_lines(&self) -> Vec<String> {
        if let Some(m) = &self.merged {
            return m.clone();
        }
        match &self.versions {
            Some(v) => v
                .winner
                .and_then(|(w, _)| v.sources.get(w))
                .map(|s| s.text.lines().map(str::to_owned).collect())
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    fn winner(&self) -> Option<usize> {
        self.versions.as_ref()?.winner.map(|(w, _)| w)
    }

    /// The path of the selected overridden file.
    fn selected_file_path(&self) -> Option<String> {
        match (self.selected?, &self.analysis) {
            (Item::File(i), Some(a)) => Some(a.report.files.get(i)?.path.clone()),
            _ => None,
        }
    }

    /// Sets the scripts saved with the object, right after the undo step
    /// of the change that brought them. No scripts leaves what the patch
    /// records for the object alone.
    fn set_ai_scripts(&mut self, scripts: Option<Vec<ai::MergedScript>>) {
        let old = std::mem::replace(&mut self.ai_scripts, scripts.filter(|s| !s.is_empty()));
        self.script_history.push((self.undo.len(), old));
    }

    /// Shows script `at` of the scripts version `n` differs on, its right
    /// side ready to edit.
    fn show_inline(&mut self, n: usize, at: usize) {
        let Some(c) = self.versions.as_ref().and_then(|v| v.inline.get(n)).and_then(|scripts| scripts.get(at)) else {
            return;
        };
        let edit = InlineEdit {
            editor: code_editor::Content::with_text(&c.right.text),
            name: inline_default_name(c),
            banner: None,
            running: None,
        };
        self.stop_inline();
        self.inline_open = Some((n, at));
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
        let (Some((n, at)), Some(versions), Some(edit)) = (self.inline_open, &self.versions, &mut self.inline_edit) else {
            return Task::none();
        };
        let Some(c) = versions.inline.get(n).and_then(|scripts| scripts.get(at)) else {
            return Task::none();
        };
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

    /// The scripts one version and the merge differ on, side by side, with
    /// the version's side editable: merge it with AI, then save it under a
    /// script name.
    fn inline_sheet<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let (n, at) = self.inline_open?;
        let scripts = self.versions.as_ref()?.inline.get(n)?;
        let edit = self.inline_edit.as_ref()?;
        let comparison = scripts.get(at)?;
        let picks = row(scripts.iter().enumerate().map(|(i, s)| {
            button(text(s.left.name.as_str()).font(MONO).size(12))
                .padding([9, 16])
                .on_press(Message::InlineSelect(i))
                .style(move |_, st| filter_chip(p, i == at, st))
                .into()
        }))
        .spacing(6);
        let left = crate::tool_ui::code_pane(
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
            .style(move |_, _| text_editor::Style {
                background: Background::Color(c(p.container_low)),
                border: Border {
                    radius: 0.0.into(),
                    width: 0.0,
                    color: Color::TRANSPARENT,
                },
                placeholder: c(p.muted),
                value: c(p.on_window),
                selection: c(p.secondary),
            });
        let right = column![
            column![
                text(comparison.right.source_label.as_str()).size(14),
                text(comparison.right.path.as_str()).font(MONO).size(11).color(c(p.muted))
            ]
            .spacing(2),
            container(editor)
                .width(Fill)
                .height(Fill)
                .style(move |_| surface(p.container_low, p.on_window, 20.0)),
        ]
        .spacing(10);
        let panes = row![container(left).width(Length::FillPortion(1)), container(right).width(Length::FillPortion(1))]
            .spacing(12)
            .height(Fill);
        let merge = if running {
            button(centered(text(t!("Stop")).size(14), 44.0))
                .padding([0, 18])
                .on_press(Message::InlineStop)
                .style(move |_, s| pill(p.secondary, p.on_window, s))
        } else {
            button(centered(
                row![icon(icons::AI, 18, p.on_accent), text(t!("Merge with AI")).size(14).color(c(p.on_accent))]
                    .spacing(8)
                    .align_y(iced::Center),
                44.0,
            ))
            .padding([0, 18])
            .on_press(Message::InlineMerge)
            .style(move |_, s| pill(p.accent, p.on_accent, s))
        };
        let save = button(centered(text(t!("Save to Patch")).size(14), 44.0))
            .padding([0, 18])
            .on_press_maybe((!running).then_some(Message::InlineSave))
            .style(move |_, s| pill(p.secondary, p.on_window, s));
        let name = text_input(&t!("Save as script name"), &edit.name)
            .on_input(Message::InlineName)
            .size(14)
            .padding([13, 16])
            .style(move |_, s| search_field(p, s));
        let banner: Element<'a, Message> = match &edit.banner {
            Some((message, failed)) => text(message.as_str()).size(12).color(c(if *failed { p.error } else { p.muted })).into(),
            None if running => text(t!("Merging…")).size(12).color(c(p.muted)).into(),
            None => space().into(),
        };
        let controls = row![name, merge, save].spacing(8).align_y(iced::Center);
        let close = button(centered(text(t!("Close")).size(14), 44.0))
            .padding([0, 18])
            .on_press(Message::InlineClose)
            .style(move |_, s| pill(p.secondary, p.on_window, s));
        let title = tnf!("Inline Script ({count})", "Inline Scripts ({count})", count = scripts.len());
        let card = container(
            column![
                text(title).size(22),
                scrollable(picks).direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::default())),
                panes,
                controls,
                row![banner, space().width(Fill), close].align_y(iced::Center),
            ]
            .spacing(12),
        )
        .padding(22)
        .width(1000)
        .height(700)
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
        .on_press(Message::InlineClose);
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }

    /// Focuses the search field of the queue, with its text selected.
    pub fn focus_search(&self) -> Task<Message> {
        iced::widget::operation::focus(search_id()).chain(iced::widget::operation::select_all(search_id()))
    }

    /// The dedicated merge pane, after every read-only source pane.
    fn editable_pane(&self) -> usize {
        self.versions.as_ref().map_or(0, |v| editable_version(v))
    }

    /// The text buffer behind one source pane or the dedicated merge pane.
    fn editor_mut(&mut self, n: usize) -> &mut code_editor::Content {
        if n == self.editable_pane() {
            &mut self.merge_editor
        } else {
            &mut self.source_editors[n]
        }
    }

    /// Scroll the other text panes to the lines that sit beside the line at
    /// the top of pane `from`, following the diff between the versions so a
    /// block only one of them has doesn't push the rest out of step.
    /// Scrolling their buffers doesn't produce another scroll action, so
    /// there is no echo to guard against. The base game's reference pane,
    /// when shown, follows the merge.
    fn scroll_editors(&mut self, from: usize) -> Task<Message> {
        let Some(v) = self.versions.clone() else { return Task::none() };
        let Some(editor) = self.editor_ref(from) else { return Task::none() };
        let (Some(top), lines) = (editor.scroll_top(), editor.line_count()) else {
            return Task::none();
        };
        let editable = self.editable_pane();
        let top = clamp_top(top, lines);
        let top = if from == editable { top } else { self.version_line(from, top) };
        let merge = self.merge_lines().join("\n");
        let data: Vec<Arc<PaneData>> = (0..v.sources.len()).map(|n| self.pane_data_in(n, &merge)).collect();
        let in_merge = if from == editable {
            Some(top)
        } else {
            counterpart(&data[from].diff.rows, false, top)
        };
        let Some(in_merge) = in_merge else { return Task::none() };
        let mut targets: Vec<(usize, usize)> = (0..v.sources.len())
            .filter(|&n| n != from)
            .filter_map(|n| counterpart(&data[n].diff.rows, true, in_merge).map(|line| (n, line)))
            .collect();
        if from != editable {
            targets.push((editable, in_merge));
        }
        for (n, line) in targets {
            let line = if n == editable { line } else { self.shown_line(n, line) };
            self.editor_mut(n).scroll_to_line(line);
        }
        if v.vanilla.is_some() && self.compare == Compare::Base {
            let draft = self.pane_data_in(editable, &merge);
            let line = counterpart(&draft.base_diff.rows, true, in_merge).unwrap_or(0);
            return iced::widget::operation::scroll_to(
                pane_id(0),
                iced::widget::operation::AbsoluteOffset {
                    x: None,
                    y: Some(line as f32 * BASE_ROW_HEIGHT),
                },
            );
        }
        Task::none()
    }

    /// Scrolls the panes to the first line of the selected difference's
    /// hunk: the source pane holding it, and the draft along the alignment.
    /// What moving to a difference scrolls to in the GTK app. Nothing
    /// scrolls while there is no difference or its hunk is missing.
    fn scroll_to_change(&mut self) -> Task<Message> {
        let Some(change) = self.change else { return Task::none() };
        let Some(hunk) = self.pane_data_for(change.version).diff.hunks.get(change.hunk).cloned() else {
            return Task::none();
        };
        let editable = self.editable_pane();
        let line = hunk.left.start.min(self.merge_lines().len().saturating_sub(1));
        self.editor_mut(editable).scroll_to_line(line);
        self.scroll_editors(editable)
    }

    /// Runs `act` on pane `n`'s editor and, when that moved its view (typing,
    /// arrows, paging, dragging a selection past an edge as well as the
    /// wheel), scrolls the other panes along.
    fn act_on_pane(&mut self, n: usize, act: impl FnOnce(&mut Self)) -> Task<Message> {
        let before = self.editor_ref(n).and_then(code_editor::Content::scroll_top);
        act(self);
        let after = self.editor_ref(n).and_then(code_editor::Content::scroll_top);
        match (before, after) {
            (Some(a), Some(b)) if (a - b).abs() > f32::EPSILON => self.scroll_editors(n),
            _ => Task::none(),
        }
    }

    /// Applies an editor action to the merge draft and mirrors the result
    /// into the merge being built.
    fn perform_merge(&mut self, action: text_editor::Action) {
        if !self.editing {
            return;
        }
        let edits = action.is_edit();
        self.merge_editor.perform(action);
        if edits {
            let text = self.merge_editor.text();
            self.merged = Some(edited_merge_lines(&text));
            self.refocus();
        }
    }

    /// Deletes the merge draft's selection, handing it to the clipboard.
    fn cut_selection(&mut self) -> Task<Message> {
        let Some(selection) = self.merge_editor.selection() else {
            return Task::none();
        };
        self.perform_merge(text_editor::Action::Edit(text_editor::Edit::Delete));
        iced::clipboard::write(selection)
    }

    /// Inserts what the clipboard held; nothing happens when it held none.
    fn paste_text(&mut self, text: Option<String>) {
        if let Some(text) = text {
            self.perform_merge(text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(text))));
        }
    }

    /// The text buffer behind one version pane, for reading.
    fn editor_ref(&self, n: usize) -> Option<&code_editor::Content> {
        if n == self.editable_pane() {
            Some(&self.merge_editor)
        } else {
            self.source_editors.get(n)
        }
    }

    /// Whether the open conflict is Paradox script (not localisation).
    fn can_lint(&self) -> bool {
        match (self.selected, &self.analysis) {
            (Some(Item::Object(_)), _) => true,
            (Some(Item::File(i)), Some(a)) => a.report.files.get(i).is_some_and(|f| is_script_path(&f.path)),
            _ => false,
        }
    }

    /// Repairs misplaced braces in the merge draft. The fix is one undo step.
    fn lint_merge(&mut self) -> Notice {
        let category = match (self.selected, &self.analysis) {
            (Some(Item::Object(i)), Some(a)) => a.report.objects.get(i).map(|c| c.category.clone()),
            (Some(Item::File(i)), Some(a)) => a.report.files.get(i).map(|f| f.path.clone()),
            _ => None,
        }
        .unwrap_or_default();
        let text = self.merge_editor.text();
        let Some(repair) = drukhal_core::merge::lint::repair_nesting(&category, &text) else {
            return Some(if drukhal_core::paradox::script::parse(&text).is_ok() {
                (t!("No brace problems found"), false)
            } else {
                (t!("The braces couldn't be fixed automatically"), true)
            });
        };
        self.undo.push(self.merged.clone());
        self.merged = Some(edited_merge_lines(&repair.text));
        self.merge_editor = rebuilt(&self.merge_editor, &repair.text);
        self.refocus();
        let mut message = repair.fixes.join("; ");
        if !repair.damaged.is_empty() {
            let keys: Vec<&str> = repair.damaged.iter().map(|d| d.key.as_str()).collect();
            message.push_str(". ");
            message.push_str(&tf!("Check the nesting inside: {objects}", objects = keys.join(", ")));
        }
        Some((message, !repair.damaged.is_empty()))
    }

    fn open_block_menu(&mut self, block: Block) -> Task<Message> {
        self.menu = Some((MenuKind::Block(block), Point::ORIGIN));
        self.focus = Some(block);
        self.change = self.change_from_block(block);
        Task::none()
    }

    /// Cached diff/highlight data for one pane. The key includes the merge
    /// text, so an edit can't show stale blocks, and a redraw or a move to
    /// another difference of a large file doesn't recompute hunks.
    fn pane_data_for(&self, n: usize) -> Arc<PaneData> {
        self.pane_data_in(n, &self.merge_lines().join("\n"))
    }

    /// [`Self::pane_data_for`] when the merge text is already at hand.
    fn pane_data_in(&self, n: usize, merge: &str) -> Arc<PaneData> {
        let (Some(v), Some(item)) = (self.versions.as_ref(), self.selected) else {
            return Arc::new(PaneData::default());
        };
        let key = PaneKey {
            item,
            version: n,
            merge: merge.to_owned(),
            compare: self.compare,
            ignore_spacing: self.ignore_spacing,
        };
        if let Some(data) = self.panes.borrow().get(&key) {
            return data.clone();
        }
        let data = Arc::new(compute_pane_data(v, n, &key.merge, key.compare, key.ignore_spacing));
        let mut panes = self.panes.borrow_mut();
        // Bound the memory held for long editing sessions.
        if panes.len() >= 48 {
            panes.clear();
        }
        panes.insert(key, data.clone());
        data
    }

    /// Every block of the source versions that the merge lacks, in reading
    /// order (version by version). The dedicated draft pane has no blocks of
    /// its own to add.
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
        self.focus = self.focus.and_then(|f| {
            blocks
                .iter()
                .copied()
                .find(|b| *b == f)
                .or_else(|| blocks.iter().copied().find(|b| b.version == f.version && b.hunk >= f.hunk))
                .or_else(|| blocks.last().copied())
        });
        let changes = self.changes();
        self.change = self
            .focus
            .and_then(|f| self.change_from_block(f))
            .or_else(|| self.change.filter(|c| changes.contains(c)));
        self.refresh_folds();
    }

    /// The line a read-only pane shows for line `line` of its version.
    fn shown_line(&self, n: usize, line: usize) -> usize {
        self.foldings.get(n).map_or(line, |folding| folding.to_shown(line))
    }

    /// The line of a read-only pane's version that its line `shown` shows.
    fn version_line(&self, n: usize, shown: usize) -> usize {
        self.foldings.get(n).map_or(shown, |folding| folding.to_line(shown))
    }

    /// The text selected in pane `n`. Where the selection takes in a fold's
    /// marker, the lines the fold hides come from the version's own text, so
    /// the marker never reaches the clipboard or the merge.
    fn selected_text(&self, n: usize) -> Option<String> {
        let editor = self.editor_ref(n)?;
        let plain = editor.selection()?;
        let (Some(folding), Some(v)) = (self.foldings.get(n), &self.versions) else {
            return Some(plain);
        };
        let cursor = editor.cursor();
        let Some(anchor) = cursor.selection else { return Some(plain) };
        let (start, end) = if (anchor.line, anchor.column) <= (cursor.position.line, cursor.position.column) {
            (anchor, cursor.position)
        } else {
            (cursor.position, anchor)
        };
        if !(start.line..=end.line).any(|line| folding.run_at(line).is_some()) {
            return Some(plain);
        }
        let lines: Vec<&str> = v.sources.get(n)?.text.lines().collect();
        let (first, from) = folding
            .run_at(start.line)
            .map_or_else(|| (folding.to_line(start.line), start.column), |run| (run.start, 0));
        let (last, to) = folding
            .run_at(end.line)
            .map_or_else(|| (folding.to_line(end.line), Some(end.column)), |run| (run.end - 1, None));
        let chars = |line: &str, from: usize, to: Option<usize>| {
            line.chars()
                .skip(from)
                .take(to.map_or(usize::MAX, |to| to.saturating_sub(from)))
                .collect::<String>()
        };
        let picked: Vec<String> = (first..=last)
            .map(|l| {
                let line = lines.get(l).copied().unwrap_or_default();
                chars(line, if l == first { from } else { 0 }, if l == last { to } else { None })
            })
            .collect();
        Some(picked.join("\n"))
    }

    /// Opens the fold whose marker line the cursor of read-only pane `n` is on.
    fn open_fold_at_cursor(&mut self, n: usize) {
        let Some(line) = self.source_editors.get(n).map(|editor| editor.cursor().position.line) else {
            return;
        };
        if let Some(run) = self.foldings.get(n).and_then(|folding| folding.run_at(line)) {
            self.opened_folds.insert((n, run.start));
            self.refresh_folds();
        }
    }

    /// Folds, or unfolds, the read-only panes to match Changed Lines Only and
    /// the merge. A pane is rebuilt only when what it folds has changed; its
    /// first visible line and cursor stay on the same line of the version.
    fn refresh_folds(&mut self) {
        let Some(v) = self.versions.clone() else { return };
        let editable = self.editable_pane();
        for n in (0..v.sources.len()).filter(|&n| n != editable) {
            let runs = if self.fold {
                self.pane_data_for(n)
                    .fold_runs
                    .iter()
                    .filter(|run| !self.opened_folds.contains(&(n, run.start)))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            let new = Folding::new(runs);
            let old = self.foldings.get(n).cloned().unwrap_or_default();
            if new == old {
                continue;
            }
            if let Some(editor) = self.source_editors.get(n) {
                let text = if new.is_empty() {
                    v.sources[n].text.clone()
                } else {
                    new.text(&self.pane_data_for(n).lines, fold_marker)
                };
                let (cursor, top) = (editor.cursor().position, editor.scroll_top());
                let mut fresh = code_editor::Content::with_text(&text);
                let line = new.to_shown(old.to_line(cursor.line)).min(fresh.line_count().saturating_sub(1));
                let column = fresh.line(line).map_or(0, |l| cursor.column.min(l.text.chars().count()));
                fresh.move_to(text_editor::Cursor {
                    position: text_editor::Position { line, column },
                    selection: None,
                });
                if let Some(top) = top {
                    let version_top = old.to_line(clamp_top(top, editor.line_count()));
                    fresh.scroll_to_line(new.to_shown(version_top).min(fresh.line_count().saturating_sub(1)));
                }
                self.source_editors[n] = fresh;
            }
            if self.foldings.len() <= n {
                self.foldings.resize(n + 1, Folding::default());
            }
            self.foldings[n] = new;
        }
    }

    /// The line diff between the merge and one version.
    fn version_diff(&self, version: usize) -> Diff {
        let Some(source) = self.versions.as_ref().and_then(|v| v.sources.get(version)) else {
            return Diff::default();
        };
        line_diff(&self.merge_lines().join("\n"), &source.text, self.ignore_spacing)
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
        let local = hunks(&theirs, &merge, self.ignore_spacing).get(block.hunk)?.clone();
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
        let blocks = hunks(&theirs, &merge, self.ignore_spacing);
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
        let Some(h) = hunks(&source, &merge, self.ignore_spacing).get(block.hunk).cloned() else {
            return;
        };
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
        self.sync_editor();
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
                let defs = a
                    .report
                    .objects
                    .iter()
                    .find(|c| &c.category == category && &c.key == key)
                    .map(|c| {
                        c.definitions
                            .iter()
                            .filter_map(|d| Some((source_mod(d.mod_position)?, d.file.clone())))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if defs.is_empty() && !(stale.content && !stale.untracked) {
                    return Err(t!(
                        "Its mods don't conflict over it any more. Remove it from the patch, or enable them and rescan."
                    ));
                }
                patch::object_prints(category, key, game_dir.as_deref(), &defs)
            }
            None => {
                let mods = a
                    .report
                    .files
                    .iter()
                    .find(|f| f.path.eq_ignore_ascii_case(&stale.path))
                    .map(|f| f.mods.iter().filter_map(|&m| source_mod(m)).collect::<Vec<_>>())
                    .unwrap_or_default();
                if mods.is_empty() {
                    return Err(t!(
                        "Its mods don't conflict over it any more. Remove it from the patch, or enable them and rescan."
                    ));
                }
                patch::file_prints(&stale.path, game_dir.as_deref(), &mods)
            }
        };
        Ok(prints)
    }

    /// Keeps every outdated merge (or, with `untracked`, every one saved by an
    /// older version) as it is, tracking what its sources hold now. A merge
    /// whose mods are no longer in the scan is left for the player to look at.
    fn keep_all(&self, library: &mut Library, untracked: bool) -> (String, bool) {
        if library.patch.is_none() {
            return (t!("The merged patch couldn't be opened"), true);
        }
        let merges = library.still_outdated(untracked);
        if merges.is_empty() {
            return (t!("Nothing to keep: the merges changed since the last check"), true);
        }
        let mut left = 0;
        let ready: Vec<(patch::Stale, Vec<Print>)> = merges
            .into_iter()
            .filter_map(|stale| match self.current_prints(library, &stale) {
                Ok(prints) => Some((stale, prints)),
                Err(_) => {
                    left += 1;
                    None
                }
            })
            .collect();
        match library.keep_merges(&ready) {
            Err(e) => (e, true),
            Ok(0) => (
                t!("Its mods don't conflict over these any more. Remove them from the patch, or enable the mods and rescan."),
                true,
            ),
            Ok(kept) => {
                let done = tnf!("Kept {count} merge as it is", "Kept {count} merges as they are", count = kept);
                if left > 0 {
                    (
                        tf!("{kept}; {left} left because their mods aren't in the scan", kept = done, left = left),
                        false,
                    )
                } else {
                    (done, false)
                }
            }
        }
    }

    /// Asks the configured AI provider to merge the object, off the UI thread.
    fn merge_ai(&mut self, library: &Library) -> Task<Message> {
        let (Some(versions), Some(item), Some(a)) = (self.versions.clone(), self.selected, self.analysis.clone()) else {
            return Task::none();
        };
        if matches!(self.ai, Some(Ai::Running)) {
            return Task::none();
        }
        let run = self.ai_progress.run.wrapping_add(1);
        let cancel = ai::CancelToken::new();
        self.ai_progress = AiProgress {
            run,
            cancel: Some(cancel.clone()),
            ..AiProgress::default()
        };
        self.ai = Some(Ai::Running);
        let settings = library.settings.clone();
        let game_version = library.game_version().map(str::to_owned);
        let game_dir = library.game_dir();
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
                    let (category, key, path) = match item {
                        Item::Object(i) => (a.report.objects[i].category.clone(), a.report.objects[i].key.clone(), None),
                        Item::File(i) => {
                            let path = a.report.files[i].path.clone();
                            (
                                drukhal_core::merge::file_merge::category(&path),
                                path.rsplit('/').next().unwrap_or(&path).to_owned(),
                                Some(path),
                            )
                        }
                    };
                    let inline = match &path {
                        Some(_) => Vec::new(),
                        None => {
                            let texts: Vec<(String, String)> = versions.sources.iter().map(|s| (s.label.clone(), s.text.clone())).collect();
                            let roots: Vec<inline_scripts::ScriptRoot> = a
                                .roots
                                .iter()
                                .enumerate()
                                .filter_map(|(position, root)| {
                                    Some(inline_scripts::ScriptRoot {
                                        id: a.ids.get(position)?.clone(),
                                        label: a.name(position).to_owned(),
                                        root: root.clone()?,
                                    })
                                })
                                .collect();
                            inline_scripts::replacement_groups(versions.vanilla.as_ref().map(|v| v.text.as_str()), &texts, &roots, game_dir.as_deref())
                        }
                    };
                    let ctx = ai::MergeContext {
                        is_fios: conflicts::is_fios(&category),
                        category,
                        key,
                        game_version,
                        winner: versions
                            .winner
                            .map(|(w, reason)| (versions.positions[w], versions.sources[w].label.clone(), reason)),
                        load_positions: versions.positions.clone(),
                        prints: versions.prints.clone(),
                        inline,
                        ..Default::default()
                    };
                    let checked = match &path {
                        Some(path) => ai::merge_file_checked_cancellable(
                            &provider,
                            &ctx,
                            path,
                            versions.vanilla.as_ref(),
                            &versions.sources,
                            None,
                            Some(&cancel),
                            &mut |p| {
                                let _ = tx.send(p);
                            },
                        )?,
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
            },
        ))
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
                    (
                        Scope::Key {
                            key: scan::object_key(&c.category, &c.key),
                            label: tf!("Only {key}", key = c.key.as_str()),
                        },
                        1,
                        t!("Just this conflict."),
                    ),
                    (
                        Scope::Key {
                            key: scan::objects_folder_key(&c.category),
                            label: tf!("Everything in {folder}", folder = c.category.as_str()),
                        },
                        count(&|it| matches!(it, Item::Object(k) if a.report.objects[k].category == c.category)),
                        t!("Every object conflict in this folder, now and after later scans."),
                    ),
                    (
                        Scope::Rule {
                            rule: scan::mods_rule(&mods),
                            label: tf!("Whenever {mods} conflict", mods = mods.join(" & ")),
                        },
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
                    (
                        Scope::Key {
                            key: scan::file_key(&f.path),
                            label: tf!("Only {file}", file = f.path.as_str()),
                        },
                        1,
                        t!("Just this file."),
                    ),
                    (
                        Scope::Key {
                            key: scan::files_folder_key(&folder),
                            label: tf!("Every file in {folder}", folder = folder.as_str()),
                        },
                        count(&|it| matches!(it, Item::File(k) if scan::file_folder(&a.report.files[k].path).eq_ignore_ascii_case(&folder))),
                        t!("Every file override in this folder."),
                    ),
                    (
                        Scope::Rule {
                            rule: scan::mods_rule(&mods),
                            label: tf!("Whenever {mods} conflict", mods = mods.join(" & ")),
                        },
                        0,
                        t!("Any conflict between exactly these mods, wherever it is. Saved as an ignore rule."),
                    ),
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

    pub fn header_actions<'a>(&'a self, p: &'a Palette, tight: bool) -> Element<'a, Message> {
        let when = match (&self.analysis, self.scanning) {
            _ if tight => String::new(),
            (_, true) => t!("Scanning…"),
            (Some(a), false) => tf!("Scanned in {seconds} s", seconds = format!("{:.1}", a.seconds)),
            (None, false) => String::new(),
        };
        row![
            text(when).size(13).color(c(p.muted)),
            button(centered(
                text(if self.merging_simple { t!("Merging…") } else { t!("Merge simple ones") }).size(14),
                44.0
            ))
            .padding([0, 18])
            .on_press_maybe(
                (!self.scanning && !self.merging_simple && self.analysis.as_ref().is_some_and(|a| !a.simple.is_empty())).then_some(Message::MergeSimple)
            )
            .style(move |_, s| pill(p.accent, p.on_accent, s)),
            button(centered(
                row![icon(icons::REFRESH, 16, p.on_window), text(t!("Rescan")).size(14)]
                    .spacing(8)
                    .align_y(iced::Center),
                44.0
            ))
            .padding([0, 18])
            .on_press_maybe((!self.scanning).then_some(Message::Scan))
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
            button(centered(
                row![icon(icons::HIDE, 16, p.on_window), text(t!("Rules…")).size(14)]
                    .spacing(8)
                    .align_y(iced::Center),
                44.0
            ))
            .padding([0, 18])
            .on_press_maybe(self.analysis.is_some().then_some(Message::OpenRules))
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
        ]
        .spacing(12)
        .align_y(iced::Center)
        .into()
    }

    pub fn status_line(&self, library: &Library) -> String {
        match &self.analysis {
            Some(a) => {
                let standing = self.standings(library);
                let (total, done) = self.progress(&standing);
                tf!(
                    "{count} conflicts between {mods} mods · {done} done · {hidden} ignored",
                    count = total,
                    mods = a.names.len(),
                    done = done,
                    hidden = self.ignored.len()
                )
            }
            None => String::new(),
        }
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let main: Element<'a, Message> = match (self.view, &self.analysis) {
            (View::Behind, _) => self.behind.view(library, p).map(Message::Behind),
            (View::Order, _) => self.order.view(library, p).map(Message::Order),
            (View::Script, _) => self.script.view(library, p).map(Message::Script),
            (_, None) => placeholder(
                p,
                if self.scanning { t!("Scanning your mods…") } else { t!("Not scanned yet") },
                if self.scanning {
                    t!("Reading every enabled mod's files. A big load order takes a minute the first time; later scans only read what changed.")
                } else {
                    t!("Scan the load order to find where mods overwrite each other.")
                },
            ),
            (View::Ignored, Some(_)) => self.ignored(library, p),
            (View::Patches, Some(_)) => self.patches(library, p),
            (View::Lookup, Some(a)) => self.lookup_view(p, a),
            (View::Queue, Some(a)) => row![self.queue_pane(library, p, a), self.detail(library, p, a)].spacing(12).into(),
        };
        row![self.rail(library, p), main].spacing(12).height(Fill).into()
    }

    /// What the app draws over everything: the context menu, the ignore
    /// sheet, or a tool's own sheet.
    pub fn overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        self.ignore_rules
            .overlay(p)
            .map(|element| element.map(Message::IgnoreRules))
            .or_else(|| self.ignore_sheet(p))
            .or_else(|| self.inline_sheet(p))
            .or_else(|| self.menu(p))
            .or_else(|| self.behind.overlay(p).map(|element| element.map(Message::Behind)))
            .or_else(|| self.script.overlay(p).map(|element| element.map(Message::Script)))
    }

    pub fn set_merge_all_busy(&mut self, busy: bool) {
        self.merge_all_busy = busy;
    }

    pub fn place_menu(&mut self, at: Point) {
        if let Some((_, place)) = &mut self.menu {
            *place = at;
        }
    }

    fn rail<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let outdated = outdated_count(&library.stale);
        let item = |v: View, label: String, glyph: &'static [u8]| {
            let selected = v == self.view;
            let fg = if selected { p.on_window } else { p.muted };
            let button = button(container(icon(glyph, 20, fg)).center_x(Fill))
                .width(52)
                .padding([6, 0])
                .on_press(Message::View(v))
                .style(move |_, s| if selected { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) });
            let button: Element<'a, Message> = if v == View::Patches && outdated > 0 {
                let badge = container(text(outdated.to_string()).size(10).color(c(p.on_window)))
                    .padding([1, 5])
                    .style(move |_| surface(p.warning, p.on_window, 999.0));
                stack![button, container(badge).width(52).align_x(iced::alignment::Horizontal::Right)].into()
            } else {
                button.into()
            };
            column![button, text(label).size(11).color(c(fg))].spacing(4).align_x(iced::Center)
        };
        container(
            column![
                item(View::Queue, t!("Queue"), icons::WARNING),
                item(View::Lookup, t!("Look up"), icons::SEARCH),
                item(View::Patches, t!("Patch"), icons::PATCH),
                item(View::Ignored, t!("Ignored"), icons::HIDE),
                item(View::Behind, t!("Game update"), icons::GAMES),
                item(View::Order, t!("Load order"), icons::LIST),
                item(View::Script, t!("Scripts"), icons::INFO),
            ]
            .spacing(10)
            .align_x(iced::Center),
        )
        .width(76)
        .height(Fill)
        .padding([14, 8])
        .style(move |_| card(p))
        .into()
    }

    fn queue_pane<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis) -> Element<'a, Message> {
        let standing = self.standings(library);
        let (total, done) = self.progress(&standing);
        let progress = {
            let w = 300.0 * done as f32 / total.max(1) as f32;
            row![
                container(space()).width(w).height(8).style(move |_| surface(p.success, p.success, 4.0)),
                container(space())
                    .width(Fill)
                    .height(8)
                    .style(move |_| surface(p.container_high, p.container_high, 4.0))
            ]
            .spacing(2)
        };
        let filters = row(Filter::ALL.iter().map(|&f| {
            let on = f == self.filter;
            button(text(f.label()).size(12))
                .padding([6, 12])
                .on_press(Message::Filter(f))
                .style(move |_, s| filter_chip(p, on, s))
                .into()
        }))
        .spacing(4)
        .wrap();
        let status_of = |item: Item| standing.get(&item).copied().unwrap_or(Status::NeedsMerge);
        let (sections, done_items) = self.sections_by(&status_of);
        let mut list = column![].spacing(4);
        let mut budget = QUEUE_LIMIT;
        let mut more = 0;
        for (at, items) in &sections {
            if budget == 0 {
                more += items.len();
                continue;
            }
            let group = &self.groups[*at];
            list = list.push(self.group_heading(library, p, group, items.len()));
            if self.folder_menu.as_ref() == Some(&group.key) {
                list = list.push(self.folder_actions(library, p, group));
            }
            let shown = items.len().min(budget);
            budget -= shown;
            more += items.len() - shown;
            for &i in items.iter().take(shown) {
                list = list.push(self.queue_row(p, i, status_of(i)));
            }
        }
        if more > 0 {
            list = list.push(
                container(
                    text(tnf!("{count} more; search to narrow them", "{count} more; search to narrow them", count = more))
                        .size(12)
                        .color(c(p.muted)),
                )
                .padding(10),
            );
        }
        if !done_items.is_empty() {
            let done_more = done_items.len().saturating_sub(QUEUE_LIMIT);
            let rows = column(done_items.iter().copied().take(QUEUE_LIMIT).map(|i| self.queue_row(p, i, Status::Done))).spacing(4);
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
                list = list.push(
                    container(
                        text(tnf!(
                            "{count} more; search to narrow them",
                            "{count} more; search to narrow them",
                            count = done_more
                        ))
                        .size(12)
                        .color(c(p.muted)),
                    )
                    .padding(10),
                );
            }
        }
        let mut errors: Element<'a, Message> = space().into();
        if !a.report.errors.is_empty() || !a.report.skipped.is_empty() {
            errors = button(
                text(tf!(
                    "{files} files couldn't be read, {mods} mods were skipped",
                    files = a.report.errors.len(),
                    mods = a.report.skipped.len()
                ))
                .size(11)
                .color(c(p.warning)),
            )
            .padding([4, 8])
            .on_press(Message::OpenProblems)
            .style(move |_, s| ghost(p.warning, s))
            .into();
        }
        container(
            column![
                row![
                    text(tnf!("{count} conflict", "{count} conflicts", count = total)).size(20),
                    space().width(Fill),
                    text(tnf!("{count} mod", "{count} mods", count = a.names.len())).size(12).color(c(p.muted))
                ]
                .align_y(iced::Center),
                progress,
                text(tf!("{done} done · {left} to go", done = done, left = total - done))
                    .size(11)
                    .color(c(p.muted)),
                errors,
                self.outdated_banner(library, p),
                text_input(&t!("Search objects and files"), &self.search)
                    .id(search_id())
                    .on_input(Message::Search)
                    .size(14)
                    .padding([13, 16])
                    .style(move |_, s| search_field(p, s)),
                self.mod_picker_view(p),
                filters,
                scrollable(list).height(Fill),
                self.ignored_toggle(p),
            ]
            .spacing(10),
        )
        .width(360)
        .height(Fill)
        .padding(14)
        .style(move |_| card(p))
        .into()
    }

    /// The searchable "Filter by Mod" picker, when there are mods to pick
    /// between. Its list starts with All Mods, which clears the filter.
    fn mod_picker_view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        if self.mod_picker.options().is_empty() {
            return space().into();
        }
        let selected = self
            .mod_filter
            .as_deref()
            .and_then(|id| self.mod_picker.options().iter().find(|choice| choice.id.as_deref() == Some(id)));
        iced::widget::combo_box(&self.mod_picker, &t!("Filter by Mod"), selected, Message::PickMod)
            .size(14)
            .padding([13, 16])
            .input_style(move |_, s| search_field(p, s))
            .width(Fill)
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

    /// A folder's heading in the queue, with the count of what is listed
    /// under it and the button for its actions; right-clicking it opens them too.
    fn group_heading<'a>(&'a self, library: &'a Library, p: &'a Palette, group: &'a Group, count: usize) -> Element<'a, Message> {
        let open = self.folder_menu.as_ref() == Some(&group.key);
        let ignored = library.settings.ignored.contains(&group.key);
        let actions = button(icon(icons::SETTINGS, 16, if open { p.on_window } else { p.muted }))
            .padding([4, 8])
            .on_press(Message::FolderMenu(group.key.clone()))
            .style(move |_, s| if open { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) });
        let heading = row![
            text(group.title.as_str())
                .size(12)
                .color(c(p.muted))
                .width(Fill)
                .wrapping(text::Wrapping::Glyph),
            if ignored { chip(t!("ignored"), p.muted) } else { space().into() },
            text(count.to_string()).size(12).color(c(p.muted)),
            actions,
        ]
        .spacing(8)
        .align_y(iced::Center);
        mouse_area(container(heading).padding([10, 16]))
            .on_right_press(Message::FolderMenu(group.key.clone()))
            .into()
    }

    /// What a folder heading offers: ignoring the whole folder, or making a
    /// rule for the conflicts of its folder that a mod wins.
    fn folder_actions<'a>(&'a self, library: &'a Library, p: &'a Palette, group: &'a Group) -> Element<'a, Message> {
        let ignored = library.settings.ignored.contains(&group.key);
        let mut actions = row![
            button(
                row![
                    icon(if ignored { icons::REVEAL } else { icons::HIDE }, 14, p.on_window),
                    text(if ignored { t!("Stop Ignoring Folder") } else { t!("Ignore Folder") }).size(12)
                ]
                .spacing(6)
                .align_y(iced::Center)
            )
            .padding([6, 10])
            .on_press(Message::ToggleFolderIgnored(group.key.clone()))
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
        ]
        .spacing(6);
        let analysis = self.analysis.as_ref();
        let mergeable = group.items.iter().any(|item| match item {
            Item::Object(_) => true,
            Item::File(i) => analysis.is_some_and(|a| drukhal_core::merge::file_merge::mergeable(&a.report.files[*i].path)),
        });
        if mergeable {
            let items: Vec<Item> = group.items.iter().copied().filter(|item| !self.ignored.contains_key(item)).collect();
            let open = (!items.is_empty() && !self.merge_all_busy).then(|| Message::MergeAll {
                title: group.title.clone(),
                items,
            });
            actions = actions.push(
                button(text(t!("Merge All with AI…")).size(12))
                    .padding([6, 10])
                    .on_press_maybe(open)
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
            );
        }
        if let Some(folder) = &group.folder {
            let position = self
                .mod_filter
                .as_deref()
                .and_then(|id| self.analysis.as_ref()?.ids.iter().position(|m| m == id));
            let label = match position.and_then(|m| self.analysis.as_ref()?.names.get(m)) {
                Some(name) => tf!("Ignore Where {mod_name} Wins…", mod_name = name.as_str()),
                None => t!("Ignore Where a Mod Wins…"),
            };
            actions = actions.push(
                button(text(label).size(12))
                    .padding([6, 10])
                    .on_press(Message::OpenRuleBuilder {
                        folder: Some(folder.clone()),
                        position,
                    })
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
            );
        }
        container(actions.wrap()).padding([2, 16]).into()
    }

    /// The queue's note about merges whose mods changed since, which leads
    /// to the Patch page where they are settled.
    fn outdated_banner<'a>(&self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let count = outdated_count(&library.stale);
        if count == 0 {
            return space().into();
        }
        button(
            row![
                icon(icons::WARNING, 14, p.warning),
                text(tnf!("{count} outdated merge", "{count} outdated merges", count = count))
                    .size(12)
                    .width(Fill),
                text(t!("Review")).size(12).color(c(p.muted))
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .width(Fill)
        .padding([6, 10])
        .on_press(Message::View(View::Patches))
        .style(move |_, s| pill(p.container_high, p.on_window, s))
        .into()
    }

    /// The queue's Show Ignored switch, with how many conflicts are ignored.
    fn ignored_toggle<'a>(&self, p: &'a Palette) -> Element<'a, Message> {
        if self.ignored.is_empty() && !self.show_ignored {
            return space().into();
        }
        button(
            row![
                icon(if self.show_ignored { icons::REVEAL } else { icons::HIDE }, 14, p.muted),
                text(if self.show_ignored {
                    t!("Hide ignored")
                } else {
                    tnf!("Show {count} ignored", "Show {count} ignored", count = self.ignored.len())
                })
                .size(12)
            ]
            .spacing(6)
            .align_y(iced::Center),
        )
        .padding([6, 10])
        .on_press(Message::ToggleShowIgnored)
        .style(move |_, s| pill(p.container_high, p.on_window, s))
        .into()
    }

    fn queue_row<'a>(&'a self, p: &'a Palette, item: Item, status: Status) -> Element<'a, Message> {
        let selected = self.selected == Some(item);
        let (label, _) = status_look(p, status);
        let edited = selected && self.merged.is_some();
        let analysis = self.analysis.as_deref();
        let title = match (item, analysis) {
            (Item::Object(i), Some(a)) => a.report.objects[i].key.as_str(),
            (Item::File(i), Some(a)) => file_name(&a.report.files[i].path),
            _ => "",
        };
        let row_label = self.labels.get(&item);
        let subtitle = row_label.map_or_else(String::new, |l| subtitle(l, status, self.ignored.get(&item).copied()));
        let warn: Element<'a, Message> = if status == Status::Stale {
            icon(icons::WARNING, 16, p.warning)
        } else {
            space().into()
        };
        let badge = if edited {
            filled_chip(t!("Editing"), p.accent, p.on_accent)
        } else {
            match status {
                Status::NeedsMerge | Status::Stale => filled_chip(label, p.warning, p.window),
                Status::Done => filled_chip(label, p.container.mix(p.success, 0.25), p.success),
                _ => filled_chip(label, p.container_high, p.muted),
            }
        };
        let content = row![
            column![
                text(title).font(MONO).size(12.5).wrapping(text::Wrapping::Glyph),
                text(subtitle).size(11).color(c(p.muted)).wrapping(text::Wrapping::Glyph)
            ]
            .spacing(2)
            .width(Fill),
            warn,
            badge,
        ]
        .spacing(8)
        .align_y(iced::Center);
        let main = button(content)
            .width(Fill)
            .padding(iced::Padding {
                top: 8.0,
                right: 12.0,
                bottom: 8.0,
                left: 16.0,
            })
            .on_press(Message::Select(item))
            .style(move |_, s| if selected { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) });
        let main: Element<'a, Message> = match row_label {
            Some(l) => tooltip(
                main,
                container(text(l.hover.as_str()).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Bottom,
            )
            .into(),
            None => main.into(),
        };
        if status != Status::Ignored {
            return main;
        }
        let action = self.ignored.get(&item).copied().map(stop_ignoring);
        let stop = button(
            text(if action == Some(StopIgnoring::EditRules) {
                t!("Rules…")
            } else {
                t!("Stop ignoring")
            })
            .size(12),
        )
        .padding([6, 10])
        .on_press_maybe((action != Some(StopIgnoring::UseFolderHeading)).then_some(Message::StopIgnoring(item)))
        .style(move |_, s| pill(p.container_high, p.on_window, s));
        let stop: Element<'a, Message> = if action == Some(StopIgnoring::UseFolderHeading) {
            tooltip(
                stop,
                container(text(t!("Its whole folder is ignored. Use Stop Ignoring Folder on the folder's heading.")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Left,
            )
            .into()
        } else {
            stop.into()
        };
        row![main, stop].spacing(6).align_y(iced::Center).into()
    }

    fn detail<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis) -> Element<'a, Message> {
        if self.celebrating(library) {
            return self.celebration(library, p, a);
        }
        match self.selected {
            None => placeholder(p, t!("Nothing left to resolve"), t!("Every conflict here is merged or ignored.")),
            Some(Item::File(i)) if !drukhal_core::merge::file_merge::mergeable(&a.report.files[i].path) => self.file_detail(library, p, a, &a.report.files[i]),
            Some(item) => self.object_detail(library, p, a, item),
        }
    }

    fn celebration<'a>(&'a self, library: &Library, p: &'a Palette, a: &'a Analysis) -> Element<'a, Message> {
        let (total, _) = self.progress(&self.standings(library));
        let summary = tf!(
            "{conflicts} resolved across {mods}",
            conflicts = tnf!("{count} conflict", "{count} conflicts", count = total),
            mods = tnf!("{count} mod", "{count} mods", count = a.names.len())
        );
        let another = button(text(t!("Another one")).size(13))
            .padding([8, 16])
            .on_press(Message::NextMeme)
            .style(move |_, s| pill(p.container_high, p.on_window, s));
        container(
            column![
                icon(icons::OK, 56, p.success),
                text(t!("Not a single conflict left")).font(DISPLAY).size(36),
                text(memes()[self.meme % MEME_COUNT].clone()).size(16).color(c(p.muted)).align_x(iced::Center),
                another,
                text(summary).size(12).color(c(p.muted)),
            ]
            .spacing(16)
            .align_x(iced::Center)
            .max_width(560),
        )
        .center(Fill)
        .padding(20)
        .style(move |_| card(p))
        .into()
    }

    fn file_detail<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis, f: &'a FileConflict) -> Element<'a, Message> {
        let last = f.mods.last().copied();
        let rows = column(f.mods.iter().map(|&m| {
            let wins = Some(m) == last;
            let badge: Element<'a, Message> = if wins {
                filled_chip(t!("In game if ignored"), p.accent, p.on_accent)
            } else {
                space().into()
            };
            container(
                row![
                    text(format!("#{}", m + 1)).font(MONO).size(12).color(c(p.muted)),
                    text(a.names[m].as_str()).size(15).width(Fill),
                    badge,
                    button(text(tf!("Keep {name}'s", name = short(&a.names[m]))).size(13))
                        .padding([8, 14])
                        .on_press_maybe(a.roots[m].is_some().then_some(Message::KeepFile(m)))
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(12)
                .align_y(iced::Center),
            )
            .padding([12, 16])
            .style(move |_| container::Style {
                border: Border {
                    radius: 28.0.into(),
                    width: if wins { 2.0 } else { 0.0 },
                    color: c(p.accent),
                },
                ..card(p)
            })
            .into()
        }))
        .spacing(8);
        let done = library.merged_file(&f.path);
        let copies: Element<'a, Message> = match (&self.images, images::is_image(&f.path)) {
            (Some(copies), true) if copies.readable() >= 2 => self.image_pair(p, f, copies),
            (Some(_), true) => column![
                warning_banner(
                    p,
                    t!("Fewer than two copies of this image could be read, so there is nothing to show side by side.")
                ),
                scrollable(rows).height(Fill)
            ]
            .spacing(12)
            .into(),
            (None, true) => placeholder(p, t!("Reading the images…"), String::new()),
            _ => scrollable(rows).height(Fill).into(),
        };
        let folder = scan::file_folder(&f.path);
        let file_name = text(f.path.rsplit('/').next().unwrap_or(&f.path))
            .font(MONO)
            .size(15)
            .wrapping(text::Wrapping::Glyph)
            .width(Fill);
        let heading: Element<'a, Message> = if folder.is_empty() {
            file_name.into()
        } else {
            column![
                text(folder).font(MONO).size(12).color(c(p.muted)).wrapping(text::Wrapping::Glyph).width(Fill),
                file_name
            ]
            .spacing(2)
            .width(Fill)
            .into()
        };
        column![
            row![heading, info_chip(tnf!("{count} mod", "{count} mods", count = f.mods.len()), p)]
                .spacing(10)
                .align_y(iced::Center)
                .width(Fill)
                .padding([0, 8]),
            banner(
                p,
                if done {
                    t!("The merged patch ships its own copy of this file.")
                } else {
                    t!("Several mods ship this file; the game loads only the copy from the mod that loads last. Keeping one copies it into the merged patch.")
                }
            ),
            copies,
            container(container(self.ignore_button(p)).padding(6).style(move |_| floating_bar(p))).center_x(Fill),
        ]
        .spacing(12)
        .width(Fill)
        .into()
    }

    /// Two copies of an image side by side, with the buttons that pick which
    /// two, and to keep either.
    fn image_pair<'a>(&'a self, p: &'a Palette, f: &'a FileConflict, copies: &'a images::Copies) -> Element<'a, Message> {
        let last = copies.copies.len() - 1;
        let right = self.image_right.clamp(1, last);
        let left = right - 1;
        let winner = f.mods.last().copied();
        let picks = row(copies.copies.iter().enumerate().map(|(i, copy)| {
            let on = i == left || i == right;
            button(text(copy.label.as_str()).size(13))
                .padding([9, 16])
                .on_press(Message::ImageRight(i.max(1)))
                .style(move |_, s| filter_chip(p, on, s))
                .into()
        }))
        .spacing(6);
        let card = |i: usize| -> Element<'a, Message> {
            let copy = &copies.copies[i];
            let wins = copy.position.is_some() && copy.position == winner;
            let badge: Element<'a, Message> = if wins {
                filled_chip(t!("In game if ignored"), p.accent, p.on_accent)
            } else {
                space().into()
            };
            let shown: Element<'a, Message> = match &copy.picture {
                Ok(picture) => column![
                    container(
                        iced::widget::image(picture.handle.clone())
                            .content_fit(iced::ContentFit::ScaleDown)
                            .width(Fill)
                            .height(Fill)
                    )
                    .center(Fill),
                    text(format!("{} × {} · {}", picture.width, picture.height, images::size_label(picture.bytes)))
                        .size(12)
                        .color(c(p.muted)),
                ]
                .spacing(8)
                .align_x(iced::Center)
                .height(Fill)
                .into(),
                Err(reason) => container(text(reason.as_str()).size(14).color(c(p.muted))).center(Fill).into(),
            };
            let keep: Element<'a, Message> = match copy.position {
                Some(position) if !wins => button(text(tf!("Keep {name}'s", name = short(&copy.label))).size(13))
                    .padding([8, 14])
                    .on_press_maybe(copy.picture.is_ok().then_some(Message::KeepFile(position)))
                    .style(move |_, s| pill(p.container_high, p.on_window, s))
                    .into(),
                _ => space().into(),
            };
            container(
                column![
                    row![
                        column![text(copy.label.as_str()).size(15), text(f.path.as_str()).font(MONO).size(11).color(c(p.muted))]
                            .spacing(2)
                            .width(Fill),
                        badge
                    ]
                    .spacing(10)
                    .align_y(iced::Center),
                    container(shown).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 20.0)),
                    keep,
                ]
                .spacing(10)
                .align_x(iced::Center),
            )
            .padding(16)
            .width(Length::FillPortion(1))
            .height(Fill)
            .style(move |_| container::Style {
                border: Border {
                    radius: 28.0.into(),
                    width: if wins { 2.0 } else { 0.0 },
                    color: c(p.accent),
                },
                ..card(p)
            })
            .into()
        };
        let mut body = column![scrollable(picks).direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::default()))]
            .spacing(10)
            .height(Fill);
        if copies.identical(left, right) {
            body = body.push(banner(p, t!("These two copies are identical.")));
        }
        body.push(row![card(left), card(right)].spacing(12).height(Fill)).into()
    }

    /// Opens the merge tool chosen in Preferences on two of these versions.
    fn merge_tool_button<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let label = if self.tool_running {
            t!("Waiting for merge tool…")
        } else {
            t!("Merge Tool…")
        };
        button(centered(
            row![icon(icons::TOOLS, 16, p.on_window), text(label).size(14)].spacing(6).align_y(iced::Center),
            40.0,
        ))
        .padding([0, 14])
        .on_press_maybe((!self.tool_running && self.versions.is_some()).then_some(Message::MergeTool))
        .style(move |_, s| pill(p.secondary, p.on_window, s))
        .into()
    }

    /// An object's, or a text file's, versions and the merge being built.
    fn rejection_details_view<'a>(&'a self, p: &'a Palette, rejection: &'a Rejection) -> Element<'a, Message> {
        let label = if self.rejection_details { t!("Hide details") } else { t!("Details") };
        let caret = if self.rejection_details { icons::DOWN_ARROW } else { icons::NEXT };
        let mut body = column![
            button(row![icon(caret, 14, p.muted), text(label).size(12)].spacing(8).align_y(iced::Center))
                .padding([6, 10])
                .on_press(Message::ToggleRejectionDetails)
                .style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(6);
        if self.rejection_details {
            body = body.push(
                container(
                    scrollable(text(rejection.details.as_str()).size(12).font(MONO).color(c(p.muted)).width(Fill))
                        .height(Length::Shrink)
                        .width(Fill),
                )
                .max_height(180)
                .padding([8, 10])
                .width(Fill)
                .style(move |_| surface(p.window, p.on_window, 12.0)),
            );
        }
        container(body).padding([4, 12]).width(Fill).style(move |_| card(p)).into()
    }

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
            if progress.thinking.is_empty() {
                t!("Waiting for the model…")
            } else {
                tf!("Thinking: {thought}", thought = latest.as_str())
            }
        } else if progress.output.is_empty() {
            tnf!("Reasoning ({count} word)", "Reasoning ({count} words)", count = progress.words())
        } else {
            t!("AI merge finished")
        };
        let caret = if progress.expanded { icons::DOWN_ARROW } else { icons::NEXT };
        let mut head = row![
            button(
                row![
                    icon(caret, 14, p.muted),
                    text(title).size(12).width(Fill).wrapping(iced::widget::text::Wrapping::None)
                ]
                .spacing(8)
                .align_y(iced::Center)
            )
            .padding([8, 10])
            .on_press(Message::ToggleAiReasoning)
            .style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        if running {
            head = head.push(
                button(text(t!("Stop")).size(12))
                    .padding([6, 12])
                    .on_press(Message::AiStop)
                    .style(move |_, s| pill(p.warning, p.on_window, s)),
            );
        }
        let mut body = column![head].spacing(6);
        if progress.expanded {
            let mut view = column![text(progress.thinking.as_str()).size(12).color(c(p.muted))].spacing(8);
            if !progress.output.is_empty() {
                view = view.push(
                    column![
                        text(t!("The model's answer")).size(12),
                        text(readable_answer(&progress.output)).size(12).font(MONO)
                    ]
                    .spacing(4),
                );
            }
            body = body.push(
                container(
                    scrollable(view)
                        .id(reasoning_id())
                        .on_scroll(|viewport| {
                            Message::ReasoningScrolled(at_end(viewport.absolute_offset().y, viewport.bounds().height, viewport.content_bounds().height))
                        })
                        .height(180)
                        .width(Fill),
                )
                .padding([8, 10])
                .width(Fill)
                .style(move |_| surface(p.window, p.on_window, 12.0)),
            );
        } else if running && progress.thinking.is_empty() {
            body = body.push(text(t!("What the model is thinking will appear here.")).size(11).color(c(p.muted)));
        }
        Some(container(body).padding([8, 12]).width(Fill).style(move |_| card(p)).into())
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
            button(centered(
                row![icon(glyph, 16, p.on_window), text(label).size(13)].spacing(6).align_y(iced::Center),
                34.0,
            ))
            .padding([0, 14])
            .on_press(Message::Step(by))
            .style(move |_, s| pill(p.container_high, p.on_window, s))
        };
        let has_vanilla = self.versions.as_ref().is_some_and(|v| v.vanilla.is_some());
        let mode_button = |label: String, mode: Compare| {
            let on = self.compare == mode;
            let enabled = mode == Compare::Merge || has_vanilla;
            button(centered(text(label).size(13).color(c(if enabled { p.on_window } else { p.outline })), 34.0))
                .padding([0, 14])
                .on_press_maybe(enabled.then_some(Message::Compare(mode)))
                .style(move |_, s| segment(p, on, true, s))
        };
        let compare = row![
            text(t!("Compare with")).size(12).color(c(p.muted)),
            container(row![mode_button(t!("the merge"), Compare::Merge), mode_button(t!("the base game"), Compare::Base)].spacing(4))
                .padding(4)
                .style(move |_| segment_track(p)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        let option = |label: String, tip: String, on: bool, message: Message| {
            let toggle = button(centered(text(label).size(13), 34.0))
                .padding([0, 14])
                .on_press(message)
                .style(move |_, s| segment(p, on, true, s));
            tooltip(
                toggle,
                container(text(tip).size(12))
                    .padding([6, 10])
                    .max_width(320)
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Bottom,
            )
        };
        let options = container(
            row![
                option(
                    t!("Changed Lines Only"),
                    t!("Fold runs of lines that are the same in both, keeping a few around each difference. Click a fold to open it"),
                    self.fold,
                    Message::ToggleFold
                ),
                option(
                    t!("Ignore Spacing"),
                    t!("Don't count lines that only differ in spacing or indentation"),
                    self.ignore_spacing,
                    Message::ToggleIgnoreSpacing
                ),
            ]
            .spacing(4)
            .align_y(iced::Center),
        )
        .padding(4)
        .style(move |_| segment_track(p));
        let mod_count = match item {
            Item::Object(i) => mods_of_object(&a.report.objects[i]).len(),
            Item::File(i) => a.report.files[i].mods.len(),
        };
        let name = text(title).font(MONO).size(15).wrapping(text::Wrapping::Glyph).width(Fill);
        let heading: Element<'a, Message> = match item {
            Item::File(_) if !place.is_empty() => column![
                text(place).font(MONO).size(12).color(c(p.muted)).wrapping(text::Wrapping::Glyph).width(Fill),
                name
            ]
            .spacing(2)
            .width(Fill)
            .into(),
            Item::File(_) => name.into(),
            Item::Object(_) => row![name, info_chip(place, p)].spacing(10).align_y(iced::Center).width(Fill).into(),
        };
        let head = row![
            row![heading, info_chip(tnf!("{count} mod", "{count} mods", count = mod_count), p)]
                .spacing(10)
                .align_y(iced::Center)
                .width(Fill),
            compare,
            options,
            step(t!("Previous"), icons::PREVIOUS, -1),
            step(t!("Next"), icons::NEXT, 1),
        ]
        .spacing(8)
        .align_y(iced::Center)
        .padding([0, 8]);
        let Some(v) = &self.versions else {
            return column![head, placeholder(p, t!("Reading the versions…"), String::new())]
                .spacing(12)
                .width(Fill)
                .into();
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
            (None, Compare::Base, _) => t!(
                "Coloured lines are what each mod changed from the base game; green where every mod made the same change. A bar at the left marks what you can still add to the merge."
            ),
            (None, _, true) => tf!(
                "You're building a merge on {name}'s version, the one the game uses. Right-click a highlighted block in another version, or use Alt+[ ] and Alt+A, Alt+B, Alt+R.",
                name = winner_name.as_str()
            ),
            (None, _, false) if merged => t!("The merged patch has a merge of this object. Saving again replaces it."),
            (None, _, false) => match (item, v.winner) {
                (Item::Object(i), _) if a.simple.contains_key(&i) => tf!(
                    "{reason}. In game now: {name}'s version.",
                    reason = a.simple[&i].as_str(),
                    name = winner_name.as_str()
                ),
                (Item::File(_), _) => tf!(
                    "Several mods ship this file; the game loads {name}'s copy, from the mod that loads last. Build a merge of them, or keep one.",
                    name = winner_name.as_str()
                ),
                (Item::Object(_), Some((_, reason))) => tf!(
                    "In game now: {name}'s version, because {reason}.",
                    name = winner_name.as_str(),
                    reason = reason.explain(conflicts::is_fios(&category))
                ),
                (Item::Object(_), None) => String::new(),
            },
        };
        let warning = match &self.ai {
            Some(Ai::Rejected { rejection, .. }) => Some(match (rejection.dropped_text(), rejection.others_text()) {
                (Some(changes), Some(others)) => tf!(
                    "The AI's merge left out {changes} and has {others}. Its draft is kept; fix it by hand, use it anyway, or discard it.",
                    changes = changes.as_str(),
                    others = others.as_str()
                ),
                (Some(changes), None) => tf!(
                    "The AI's merge left out {changes}. Its draft is kept; fix it by hand, use it anyway, or discard it.",
                    changes = changes.as_str()
                ),
                (None, _) => tf!(
                    "The AI's merge didn't pass the checks: {problem}. Its draft is kept; fix it by hand, use it anyway, or discard it.",
                    problem = rejection.first.as_str()
                ),
            }),
            Some(Ai::Overridden { problem }) => Some(tf!(
                "You chose to use a result that failed validation: {problem}. Check it before saving.",
                problem = problem.as_str()
            )),
            _ => None,
        };
        let panes: Element<'a, Message> = iced::widget::responsive(move |size| self.diff_panes(p, v, library, size.width))
            .height(Fill)
            .into();
        let ai_ready = library.settings.ready_provider().is_some() || library.settings.key_in_keyring;
        let rule = self.folder_and_winner().map(|(folder, position)| Message::OpenRuleBuilder {
            folder: Some(folder),
            position: Some(position),
        });
        let rule_button = |p: &'a Palette| -> Element<'a, Message> {
            button(centered(
                row![icon(icons::HIDE, 16, p.muted), text(t!("Add Rule…")).size(14).color(c(p.muted))]
                    .spacing(6)
                    .align_y(iced::Center),
                40.0,
            ))
            .padding([0, 14])
            .on_press_maybe(rule.clone())
            .style(move |_, s| ghost(p.on_window, s))
            .into()
        };
        let mut actions = if self.merged.is_some() {
            row![
                button(centered(
                    row![icon(icons::OK, 18, p.on_accent), text(t!("Save merge")).size(14).color(c(p.on_accent))]
                        .spacing(8)
                        .align_y(iced::Center),
                    40.0
                ))
                .padding([0, 18])
                .on_press(Message::SaveMerge)
                .style(move |_, s| pill(p.accent, p.on_accent, s)),
                text(tf!("{count} lines · Alt+S", count = self.merge_lines().len())).size(12).color(c(p.muted)),
                self.merge_tool_button(p),
                button(centered(text(t!("Undo")).size(14), 40.0))
                    .padding([0, 16])
                    .on_press_maybe((!self.undo.is_empty()).then_some(Message::Undo))
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
                button(centered(text(t!("Start over")).size(14).color(c(p.muted)), 40.0))
                    .padding([0, 14])
                    .on_press(Message::Reset)
                    .style(move |_, s| ghost(p.on_window, s)),
                rule_button(p),
            ]
        } else {
            let keep: Element<'a, Message> = if v.sources.len() > KEEP_BUTTONS_MAX {
                let choices: Vec<KeepChoice> = v
                    .sources
                    .iter()
                    .enumerate()
                    .map(|(n, s)| KeepChoice {
                        index: n,
                        label: format!("#{} {}", v.positions[n] + 1, s.label),
                    })
                    .collect();
                iced::widget::pick_list(choices, None::<KeepChoice>, |choice| Message::Keep(choice.index))
                    .placeholder(t!("Keep…"))
                    .text_size(14)
                    .padding([11, 16])
                    .width(260)
                    .menu_height(360)
                    .into()
            } else {
                let mut keep = row![].spacing(8);
                for (n, s) in v.sources.iter().enumerate() {
                    keep = keep.push(
                        button(centered(text(tf!("Keep {name}", name = short(&s.label))).size(14), 40.0))
                            .padding([0, 16])
                            .on_press(Message::Keep(n))
                            .style(move |_, st| pill(p.secondary, p.on_window, st)),
                    );
                }
                keep.into()
            };
            let running = matches!(self.ai, Some(Ai::Running));
            row![
                button(centered(
                    row![
                        icon(icons::AI, 18, p.on_accent),
                        text(if running { t!("Merging…") } else { t!("Merge with AI") }).size(14).color(c(p.on_accent))
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                    40.0
                ))
                .padding([0, 18])
                .on_press_maybe((!running && ai_ready && v.sources.len() + usize::from(v.vanilla.is_some()) >= 2).then_some(Message::MergeAi))
                .style(move |_, s| pill(p.accent, p.on_accent, s)),
                {
                    let stop: Element<'a, Message> = if running {
                        button(centered(text(t!("Stop")).size(14), 40.0))
                            .padding([0, 16])
                            .on_press(Message::AiStop)
                            .style(move |_, s| pill(p.warning, p.window, s))
                            .into()
                    } else {
                        space().into()
                    };
                    stop
                },
                text(if ai_ready { String::new() } else { t!("Set up AI in the settings") })
                    .size(12)
                    .color(c(p.muted)),
                keep,
                self.merge_tool_button(p),
                self.ignore_button(p),
                rule_button(p),
            ]
        };
        if matches!(self.ai, Some(Ai::Rejected { .. })) {
            actions = actions
                .push(
                    button(centered(text(t!("Use It Anyway")).size(14), 40.0))
                        .padding([0, 16])
                        .on_press(Message::UseAiAnyway)
                        .style(move |_, s| pill(p.warning, p.window, s)),
                )
                .push(
                    button(centered(text(t!("Edit by hand")).size(14), 40.0))
                        .padding([0, 16])
                        .on_press(Message::EditByHand)
                        .style(move |_, s| pill(p.secondary, p.on_window, s)),
                )
                .push(
                    button(centered(text(t!("Discard")).size(14).color(c(p.muted)), 40.0))
                        .padding([0, 14])
                        .on_press(Message::DiscardAiDraft)
                        .style(move |_, s| ghost(p.on_window, s)),
                );
        }
        if let Item::File(i) = item
            && a.report.files.get(i).is_some_and(|f| drukhal_core::merge::file_merge::mergeable(&f.path))
        {
            // One file object by object with the AI, instead of the whole
            // folder at once; not while a bulk merge is running.
            actions = actions.push(
                button(centered(text(t!("Merge File…")).size(14), 40.0))
                    .padding([0, 16])
                    .on_press_maybe((!self.merge_all_busy).then_some(Message::MergeFile(i)))
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
            );
        }
        let actions = container(
            container(actions.spacing(8).align_y(iced::Center).wrap())
                .padding(6)
                .style(move |_| floating_bar(p)),
        )
        .center_x(Fill);
        let mut banners = if warning.is_some() && why.is_empty() {
            column![]
        } else {
            column![banner(p, why)]
        };
        if let Some(message) = warning {
            banners = banners.push(warning_banner(p, message));
            if let Some(Ai::Rejected { rejection, .. }) = &self.ai {
                banners = banners.push(self.rejection_details_view(p, rejection));
            }
        }
        if let Some(reasoning) = self.reasoning_pane(p) {
            banners = banners.push(reasoning);
        }
        let hints = container(
            text(t!(
                "Right-click a block · Alt+[ ]  blocks   Alt+A above   Alt+B below   Alt+R replace   Alt+T take change   Alt+C copy over"
            ))
            .font(MONO)
            .size(11)
            .color(c(p.muted))
            .wrapping(text::Wrapping::None),
        )
        .center_x(Fill)
        .clip(true);
        column![head, banners, panes, hints, actions].spacing(12).width(Fill).into()
    }

    /// The mod panes and the merge draft. The draft keeps a comfortable
    /// width on the right; the mod panes scroll sideways once they would get
    /// narrower than [`MOD_PANE_MIN`].
    fn diff_panes<'a>(&'a self, p: &'a Palette, v: &'a Versions, library: &'a Library, width: f32) -> Element<'a, Message> {
        if v.sources.is_empty() {
            return placeholder(p, t!("No version could be read"), tf!("Missing: {mods}", mods = v.missing.join(", ")));
        }
        let has_base = self.compare == Compare::Base && v.vanilla.is_some();
        let layout = pane_layout(width, v.sources.len(), has_base);
        let merge = self.merge_lines();
        let mut mod_panes = row![].spacing(PANE_GAP).height(Fill);
        let mut bars = row![].spacing(PANE_GAP);
        if let Some(vanilla) = &v.vanilla
            && has_base
        {
            mod_panes = mod_panes.push(base_pane(p, vanilla, library.game_version(), 0, layout.base_width));
            bars = bars.push(space().width(layout.base_width));
        }
        // The change bars sit in a row above the panes, with the draft's
        // column reserving the same height, so every editor starts at one height.
        let mut any_bar = false;
        for n in 0..v.sources.len() {
            let data = self.pane_data_for(n);
            let bar = self.change_bar(p, v, n, &merge, &data);
            any_bar |= bar.is_some();
            bars = bars.push(container(bar.unwrap_or_else(|| space().into())).width(layout.mod_width));
            mod_panes = mod_panes.push(self.code_pane(p, v, n, n + usize::from(has_base), data, (layout.mod_width, layout.mod_px)));
        }
        let preview = self
            .change
            .filter(|selected| selected.version != self.editable_pane())
            .and_then(|selected| {
                Some(
                    preview_lines(
                        &self.pane_data_for(selected.version).diff,
                        v.sources.get(selected.version)?,
                        &merge,
                        selected.hunk,
                    )
                    .len(),
                )
            })
            .unwrap_or(0);
        let bars_h = if any_bar { bars_height(preview) } else { 0.0 };
        let editable = self.editable_pane();
        let draft = self.code_pane(
            p,
            v,
            editable,
            editable + usize::from(has_base),
            self.pane_data_for(editable),
            (Fill, layout.draft_px),
        );
        let below = if layout.scroll { 14.0 } else { 0.0 };
        let mods: Element<'a, Message> = if any_bar {
            column![bars.height(bars_h).clip(true), mod_panes].spacing(PANE_GAP).height(Fill).into()
        } else {
            mod_panes.into()
        };
        let mods: Element<'a, Message> = if layout.scroll {
            container(
                scrollable(mods)
                    .direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::default()))
                    .width(Fill)
                    .height(Fill),
            )
            .padding(iced::Padding {
                bottom: below,
                ..iced::Padding::ZERO
            })
            .width(Fill)
            .height(Fill)
            .into()
        } else {
            container(mods).width(layout.block).height(Fill).into()
        };
        let draft = container(
            column![space().height(bars_h), draft]
                .spacing(if any_bar { PANE_GAP } else { 0.0 })
                .height(Fill),
        )
        .padding(iced::Padding {
            bottom: below,
            ..iced::Padding::ZERO
        })
        .width(layout.draft)
        .height(Fill);
        row![mods, draft].spacing(PANE_GAP).height(Fill).into()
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
            button(container(icon(glyph, 16, p.on_window)).center(32))
                .padding(0)
                .on_press(Message::StepChange(by))
                .style(move |_, s| pill(p.secondary, p.on_window, s))
        };
        let bar = container(
            row![
                nav(icons::UP, -1),
                text(count).size(12).wrapping(text::Wrapping::None),
                nav(icons::DOWN_ARROW, 1),
                button(container(text(t!("Take change")).size(12).wrapping(text::Wrapping::None)).center_y(32))
                    .padding([0, 12])
                    .on_press_maybe(at.is_some().then_some(Message::TakeChange))
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
            ]
            .spacing(4)
            .align_y(iced::Center),
        )
        .padding(4)
        .style(move |_| floating_bar(p));
        let mut body = column![container(bar).center_x(Fill)];
        // The changed lines themselves, in a small reviewable preview.
        if let (Some(i), Some(source)) = (at, v.sources.get(n)) {
            let lines = preview_lines(d, source, merge, i);
            if !lines.is_empty() {
                let rows = column(
                    lines
                        .into_iter()
                        .map(|(line, added)| preview_row(line, p, alpha(if added { p.success } else { p.error }, 0.22))),
                )
                .spacing(2);
                body = body.push(
                    container(rows)
                        .padding([8, 14])
                        .width(Fill)
                        .style(move |_| surface(p.container_low, p.on_window, 20.0)),
                );
            }
        }
        Some(container(body.spacing(6)).padding([0, 8]).width(Fill).into())
    }

    /// One source version or the dedicated merge draft. Every pane is a code
    /// editor, so text can be selected and copied with the mouse and Ctrl+C;
    /// only the draft accepts edits. Cached diff data tints changed lines.
    fn code_pane<'a>(
        &'a self,
        p: &'a Palette,
        v: &'a Versions,
        n: usize,
        pane: usize,
        data: Arc<PaneData>,
        (width, px): (Length, f32),
    ) -> Element<'a, Message> {
        let editable = n == self.editable_pane();
        let source = (!editable).then(|| &v.sources[n]);
        let wins = !editable && Some(n) == self.winner();
        let base_mode = self.compare == Compare::Base && v.vanilla.is_some();
        let file = if editable {
            v.winner.and_then(|(w, _)| v.sources.get(w)).map_or_else(String::new, |s| s.file.clone())
        } else {
            source.unwrap().file.clone()
        };
        let badge: Element<'a, Message> = if editable {
            filled_chip(t!("Editing"), p.accent, p.on_accent)
        } else if wins {
            filled_chip(t!("In game if ignored"), p.accent, p.on_accent)
        } else {
            space().into()
        };
        let keys: Element<'a, Message> = if editable {
            text(t!("Type to edit the merge · select and copy from the left"))
                .size(11)
                .color(c(p.muted))
                .into()
        } else {
            space().into()
        };
        let scripts = v.inline.get(n).map_or(0, Vec::len);
        let inline: Element<'a, Message> = if scripts == 0 {
            space().into()
        } else {
            let label = tnf!("Inline Script ({count})", "Inline Scripts ({count})", count = scripts);
            let open = button(text(label).size(12))
                .padding([5, 10])
                .on_press(Message::OpenInline(n))
                .style(move |_, s| pill(p.container_high, p.on_window, s));
            tooltip(
                open,
                container(
                    text(t!(
                        "Compare the inline script files that differ or were replaced between this version and the merge"
                    ))
                    .size(12),
                )
                .padding([6, 10])
                .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Bottom,
            )
            .into()
        };
        let position: Element<'a, Message> = if editable {
            info_chip(t!("Draft"), p)
        } else {
            info_chip(format!("#{}", v.positions[n] + 1), p)
        };
        let name = if editable { t!("Merge draft") } else { source.unwrap().label.clone() };
        let badged = editable || wins;
        let top_room = px - 34.0 - 50.0 - if badged { 125.0 } else { 0.0 };
        let path_room = px - 34.0 - 50.0 - if scripts > 0 { 145.0 } else { 0.0 };
        let shown_name = truncate_chars(&name, (top_room.max(60.0) / 8.0) as usize);
        let shown_file = truncate_start(&file, (path_room.max(60.0) / 6.8) as usize);
        let tip = |full: String| {
            container(text(full).size(12))
                .padding([6, 10])
                .max_width(480)
                .style(move |_| surface(p.container_high, p.on_window, 8.0))
        };
        let title = tooltip(
            text(shown_name).size(15).wrapping(text::Wrapping::None),
            tip(if file.is_empty() { name.clone() } else { format!("{name}\n{file}") }),
            tooltip::Position::Bottom,
        );
        let path = tooltip(
            text(shown_file).font(MONO).size(11).color(c(p.muted)).wrapping(text::Wrapping::None),
            tip(file.clone()),
            tooltip::Position::Bottom,
        );
        let heading = column![
            row![container(title).width(Fill).clip(true), badge].spacing(10).align_y(iced::Center),
            row![container(path).width(Fill).clip(true), inline].spacing(10).align_y(iced::Center),
        ]
        .spacing(2)
        .width(Fill);
        let mut body = column![container(row![position, heading].spacing(10).align_y(iced::Center)).padding(iced::Padding {
            top: 0.0,
            right: 14.0,
            bottom: 4.0,
            left: 20.0
        }),];
        let tints = line_tints(&data, base_mode, self.lit_lines(n));
        let tints = match self.foldings.get(n) {
            Some(folding) if !editable && !folding.is_empty() => folding.per_shown(&tints, LineTint::Folded),
            _ => tints,
        };
        let colors = tints.into_iter().map(|tint| tint.color(p)).collect();
        let editor = code_editor(if editable { &self.merge_editor } else { &self.source_editors[n] })
            .id(pane_id(pane))
            .on_action(move |action| {
                if editable {
                    Message::MergeAction(action)
                } else {
                    Message::PaneAction(n, action)
                }
            })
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
            .style(move |_, _| text_editor::Style {
                background: Background::Color(c(p.container_low)),
                border: Border {
                    radius: 0.0.into(),
                    width: 0.0,
                    color: Color::TRANSPARENT,
                },
                placeholder: c(p.muted),
                value: c(p.on_window),
                selection: c(p.secondary),
            })
            .line_backgrounds(colors);
        let editor = if editable {
            editor.on_right_click(move |_| Message::OpenEditMenu(n))
        } else {
            editor.on_right_click(move |line| Message::OpenMenuAt(n, line))
        };
        body = body.push(container(editor).width(Fill).height(Fill));
        body = body.push(container(keys).padding([0, 20]));
        container(body.spacing(6))
            .padding([12, 0])
            .width(width)
            .height(Fill)
            .style(move |_| container::Style {
                border: Border {
                    radius: 28.0.into(),
                    width: if wins { 2.0 } else { 0.0 },
                    color: c(p.accent),
                },
                ..card(p)
            })
            .into()
    }

    fn menu<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let (kind, at) = self.menu?;
        let v = self.versions.as_ref()?;
        let item = |glyph: &'static [u8], label: String, key: &'static str, hint: String, msg: Message| {
            button(
                row![
                    icon(glyph, 18, p.on_window),
                    text(label).size(14).width(Fill),
                    text(hint).size(12).color(c(p.muted)),
                    text(key).size(11).font(MONO).color(c(p.muted))
                ]
                .spacing(12)
                .align_y(iced::Center),
            )
            .width(Fill)
            .padding([9, 12])
            .on_press(msg)
            .style(move |_, s| {
                let mut st = ghost(p.on_window, s);
                st.border.radius = 999.0.into();
                st
            })
        };
        let plain = |label: String, msg: Message| {
            button(text(label).size(14).width(Fill))
                .width(Fill)
                .padding([9, 12])
                .on_press(msg)
                .style(move |_, s| {
                    let mut st = ghost(p.on_window, s);
                    st.border.radius = 999.0.into();
                    st
                })
        };
        let mut items = column![].spacing(2);
        let pane = match kind {
            MenuKind::Block(block) => {
                let source: Vec<&str> = v.sources[block.version].text.lines().collect();
                let merge = self.merge_lines();
                let h = hunks(&source, &merge, self.ignore_spacing).get(block.hunk)?.clone();
                let into = short(&v.sources[self.winner()?].label);
                let what = tnf!("{count} line", "{count} lines", count = h.src.len());
                let lines = |r: &Range<usize>| {
                    if r.len() == 1 {
                        tf!("line {n}", n = r.start + 1)
                    } else {
                        tf!("lines {from}–{to}", from = r.start + 1, to = r.end)
                    }
                };
                let (above, below) = if h.dst.is_empty() {
                    (tf!("Before line {n}", n = h.dst.start + 1), tf!("Before line {n}", n = h.dst.start + 1))
                } else {
                    (tf!("Before line {n}", n = h.dst.start + 1), tf!("After line {n}", n = h.dst.end))
                };
                items = items
                    .push(
                        container(
                            text(tf!(
                                "{what} from {from} into {into}'s version",
                                what = what,
                                from = short(&v.sources[block.version].label),
                                into = into
                            ))
                            .size(12)
                            .color(c(p.muted)),
                        )
                        .padding([6, 12]),
                    )
                    .push(item(
                        icons::OK,
                        t!("Take change"),
                        "Alt+T",
                        t!("Copy this difference into the merge"),
                        Message::TakeChange,
                    ))
                    .push(item(icons::UP, t!("Add above"), "Alt+A", above, Message::Apply(Op::Above, block)))
                    .push(item(icons::DOWN_ARROW, t!("Add below"), "Alt+B", below, Message::Apply(Op::Below, block)));
                if !h.dst.is_empty() {
                    items = items.push(item(
                        icons::SWAP,
                        t!("Replace"),
                        "Alt+R",
                        tf!("{lines} of the merge", lines = lines(&h.dst)),
                        Message::Apply(Op::Replace, block),
                    ));
                }
                block.version
            }
            MenuKind::Text(n) => n,
        };
        let has_selection = self.editor_ref(pane).is_some_and(|e| e.selection().is_some());
        let editable = pane == self.editable_pane();
        if editable && has_selection {
            items = items.push(plain(t!("Cut"), Message::MenuCut));
        }
        if has_selection {
            items = items.push(plain(t!("Copy"), Message::MenuCopy(pane)));
        }
        if editable {
            items = items.push(plain(t!("Paste"), Message::MenuPaste));
        }
        items = items.push(plain(t!("Select all"), Message::MenuSelectAll(pane)));
        if editable && self.can_lint() {
            items = items.push(plain(t!("Lint this"), Message::MenuLint));
        }
        let card = container(items)
            .padding(6)
            .width(if matches!(kind, MenuKind::Block(_)) { 380 } else { 260 })
            .style(move |_| container::Style {
                shadow: Shadow {
                    color: Color::from_rgba(0.0, 0.0, 0.0, 0.35),
                    offset: Vector::new(0.0, 8.0),
                    blur_radius: 24.0,
                },
                ..surface(p.container_high, p.on_window, 24.0)
            });
        let away = mouse_area(container(space()).width(Fill).height(Fill))
            .on_press(Message::CloseMenu)
            .on_right_press(Message::CloseMenu);
        Some(stack![away, pin(card).x(at.x).y(at.y).width(Fill).height(Fill)].into())
    }

    fn ignore_sheet<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.ignore.as_ref()?;
        let options = column(sheet.scopes.iter().enumerate().map(|(i, (scope, hides, detail))| {
            let picked = i == sheet.picked;
            let dot = container(if picked {
                Element::from(container(space()).width(10).height(10).style(move |_| surface(p.accent, p.accent, 5.0)))
            } else {
                space().into()
            })
            .center(20)
            .style(move |_| container::Style {
                border: Border {
                    radius: 10.0.into(),
                    width: 2.0,
                    color: c(if picked { p.accent } else { p.outline }),
                },
                ..Default::default()
            });
            let count: Element<'a, Message> = if *hides > 0 {
                chip(tnf!("hides {count}", "hides {count}", count = *hides), if picked { p.accent } else { p.muted })
            } else {
                space().into()
            };
            button(
                row![
                    dot,
                    column![text(scope.label()).size(14), text(detail.as_str()).size(12).color(c(p.muted))]
                        .spacing(2)
                        .width(Fill),
                    count
                ]
                .spacing(14)
                .align_y(iced::Center),
            )
            .width(Fill)
            .padding([12, 14])
            .on_press(Message::PickScope(i))
            .style(move |_, s| {
                let mut st = if picked { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) };
                st.border.radius = 28.0.into();
                st
            })
            .into()
        }))
        .spacing(4);
        let card = container(
            column![
                text(t!("Ignore conflicts")).size(20),
                text(t!("Ignored conflicts leave the queue. You can bring them back from Ignored."))
                    .size(13)
                    .color(c(p.muted)),
                options,
                row![
                    space().width(Fill),
                    button(centered(text(t!("Cancel")).size(14), 44.0))
                        .padding([0, 18])
                        .on_press(Message::CloseIgnore)
                        .style(move |_, s| ghost(p.on_window, s)),
                    button(centered(
                        row![icon(icons::HIDE, 16, p.on_accent), text(t!("Ignore")).size(14).color(c(p.on_accent))]
                            .spacing(8)
                            .align_y(iced::Center),
                        44.0
                    ))
                    .padding([0, 18])
                    .on_press(Message::ConfirmIgnore)
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8),
            ]
            .spacing(14),
        )
        .padding(22)
        .width(580)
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
        .on_press(Message::CloseIgnore);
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
                    if wins {
                        filled_chip(t!("In game if ignored"), p.accent, p.on_accent)
                    } else {
                        space().into()
                    },
                ]
                .spacing(10)
                .align_y(iced::Center)
                .into()
            }))
            .spacing(4);
            let conflict = a.report.objects.iter().position(|c| c.category == object.category && c.key == object.key);
            let open: Element<'a, Message> = match conflict {
                Some(i) => button(text(t!("Open conflict")).size(12))
                    .padding([6, 12])
                    .on_press(Message::Select(Item::Object(i)))
                    .style(move |_, s| pill(p.container_high, p.on_window, s))
                    .into(),
                None => space().into(),
            };
            list = list.push(
                container(
                    column![
                        row![
                            column![
                                text(object.key.clone()).font(MONO).size(14),
                                text(object.category.clone()).size(11).color(c(p.muted))
                            ]
                            .spacing(2)
                            .width(Fill),
                            open
                        ]
                        .align_y(iced::Center),
                        defs
                    ]
                    .spacing(8),
                )
                .padding([12, 16])
                .style(move |_| panel(p)),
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
                text_input(&t!("building_research_lab_1, tech_lasers, l_english:…"), &self.lookup)
                    .on_input(Message::Lookup)
                    .size(14)
                    .padding([13, 16])
                    .style(move |_, s| search_field(p, s)),
                text(note).size(12).color(c(p.muted)),
                scrollable(list).height(Fill),
            ]
            .spacing(12)
            .max_width(900),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| card(p))
        .into()
    }

    /// What the merged patch holds, which merges went stale since their
    /// mods (or the game) changed, and what to do about those.
    fn patches<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let Some(patch) = &library.patch else {
            return placeholder(
                p,
                t!("No merged patch yet"),
                t!("Saving a merge or keeping a version creates the collection's merged patch, a mod that loads last."),
            );
        };
        let stale_of = |object: Option<&(String, String)>, path: &str| {
            library
                .stale
                .iter()
                .position(|s| s.object.as_ref() == object && (object.is_some() || s.path.eq_ignore_ascii_case(path)))
        };
        let entry = |title: String, subtitle: String, object: Option<(String, String)>, path: String| -> Element<'a, Message> {
            let stale = stale_of(object.as_ref(), &path);
            let mut actions = row![].spacing(6).align_y(iced::Center);
            let mut reasons: Element<'a, Message> = space().into();
            if let Some(at) = stale {
                let s = &library.stale[at];
                reasons = text(s.reasons.join(" ")).size(12).color(c(p.warning)).into();
                if s.pick.is_some() {
                    actions = actions.push(
                        button(text(t!("Take the new version")).size(12))
                            .padding([6, 12])
                            .on_press(Message::UpdatePick(at))
                            .style(move |_, st| pill(p.accent, p.on_accent, st)),
                    );
                }
                actions = actions.push(
                    button(text(t!("Keep as is")).size(12))
                        .padding([6, 12])
                        .on_press(Message::KeepMerge(at))
                        .style(move |_, st| pill(p.container_high, p.on_window, st)),
                );
            }
            actions = actions.push(
                button(text(t!("Open")).size(12))
                    .padding([6, 12])
                    .on_press(Message::OpenMerge(object.clone(), path.clone()))
                    .style(move |_, st| pill(p.container_high, p.on_window, st)),
            );
            actions = actions.push(
                button(text(t!("Remove")).size(12).color(c(p.error)))
                    .padding([6, 12])
                    .on_press(Message::RemoveMerge(object, path))
                    .style(move |_, st| ghost(p.error, st)),
            );
            let mark: Element<'a, Message> = if stale.is_some() {
                chip(t!("changed since"), p.warning)
            } else {
                chip(t!("up to date"), p.success)
            };
            container(
                column![
                    row![
                        column![text(title).font(MONO).size(13), text(subtitle).size(11).color(c(p.muted))]
                            .spacing(3)
                            .width(Fill),
                        mark,
                        actions
                    ]
                    .spacing(12)
                    .align_y(iced::Center),
                    reasons
                ]
                .spacing(6),
            )
            .padding([12, 16])
            .style(move |_| panel(p))
            .into()
        };
        let mut list = column![].spacing(8);
        let stale_count = library.stale.iter().filter(|s| !s.untracked).count();
        for m in patch.merges() {
            list = list.push(entry(
                m.key.clone(),
                format!("{} · {}", m.category, m.sources.join(", ")),
                Some((m.category.clone(), m.key.clone())),
                m.file.clone(),
            ));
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
                self.bulk_bar(library, p),
                scrollable(list).height(Fill),
            ]
            .spacing(12)
            .max_width(900),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| card(p))
        .into()
    }

    /// Actions on all the outdated merges at once, and on all those saved by
    /// an older version, when there are several of them.
    fn bulk_bar<'a>(&self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let outdated = library.stale.iter().filter(|s| !s.untracked).count();
        let picks = library.stale.iter().filter(|s| !s.untracked && s.pick.is_some()).count();
        let unchecked = library.stale.iter().filter(|s| s.untracked).count();
        let action = |label: String, message: Message, tone: Rgb| -> Element<'a, Message> {
            button(text(label).size(12))
                .padding([6, 12])
                .on_press(message)
                .style(move |_, s| pill(tone, p.on_window, s))
                .into()
        };
        let mut bar = column![].spacing(6);
        if outdated > 1 {
            let mut line = row![
                text(tnf!("{count} outdated merge", "{count} outdated merges", count = outdated))
                    .size(12)
                    .color(c(p.muted))
                    .width(Fill)
            ]
            .spacing(6)
            .align_y(iced::Center);
            if picks > 1 {
                line = line.push(action(
                    tnf!("Use {count} new version", "Use {count} new versions", count = picks),
                    Message::UpdateAllPicks,
                    p.accent,
                ));
            }
            line = line.push(action(t!("Keep all as they are"), Message::KeepAll(false), p.container_high));
            line = line.push(action(
                tnf!("Remove {count} from the patch", "Remove all {count} from the patch", count = outdated),
                Message::RemoveAll(false),
                p.container_high,
            ));
            bar = bar.push(line);
        }
        if unchecked > 1 {
            let line = row![
                text(tnf!(
                    "{count} merge saved by an older version",
                    "{count} merges saved by an older version",
                    count = unchecked
                ))
                .size(12)
                .color(c(p.muted))
                .width(Fill),
                action(t!("Keep all as they are"), Message::KeepAll(true), p.container_high),
                action(
                    tnf!("Remove {count} from the patch", "Remove all {count} from the patch", count = unchecked),
                    Message::RemoveAll(true),
                    p.container_high
                ),
            ]
            .spacing(6)
            .align_y(iced::Center);
            bar = bar.push(line);
        }
        bar.into()
    }

    /// The button that ignores the open conflict, or stops ignoring it.
    fn ignore_button<'a>(&self, p: &'a Palette) -> Element<'a, Message> {
        let (glyph, label, message) = match self.selected.filter(|item| self.ignored.contains_key(item)) {
            Some(item) => (icons::REVEAL, t!("Stop ignoring"), Message::StopIgnoring(item)),
            None => (icons::HIDE, t!("Ignore…"), Message::OpenIgnore),
        };
        button(centered(
            row![icon(glyph, 16, p.muted), text(label).size(14).color(c(p.muted))]
                .spacing(6)
                .align_y(iced::Center),
            40.0,
        ))
        .padding([0, 14])
        .on_press(message)
        .style(move |_, s| ghost(p.on_window, s))
        .into()
    }

    fn ignored<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let entry = |label: String, detail: String, msg: Message| -> Element<'a, Message> {
            container(
                row![
                    icon(icons::HIDE, 18, p.muted),
                    column![text(label).size(14), text(detail).size(12).color(c(p.muted))].spacing(2).width(Fill),
                    button(text(t!("Show again")).size(13))
                        .padding([8, 14])
                        .on_press(msg)
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(14)
                .align_y(iced::Center),
            )
            .padding([12, 16])
            .style(move |_| panel(p))
            .into()
        };
        let rule_card = |label: String| -> Element<'a, Message> {
            let message = Message::UnignoreRule(label.clone());
            container(
                row![
                    icon(icons::HIDE, 18, p.muted),
                    text(label).size(14).width(Fill),
                    button(text(t!("Edit")).size(13))
                        .padding([8, 14])
                        .on_press_maybe(self.analysis.is_some().then_some(Message::OpenRules))
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    button(text(t!("Show again")).size(13))
                        .padding([8, 14])
                        .on_press(message)
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(14)
                .align_y(iced::Center),
            )
            .padding([12, 16])
            .style(move |_| panel(p))
            .into()
        };
        let mut list = column![].spacing(8);
        for key in &library.settings.ignored {
            let (label, detail) = describe_key(key);
            list = list.push(entry(label, detail, Message::UnignoreKey(key.clone())));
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
                .chain(
                    a.report
                        .files
                        .iter()
                        .filter_map(|c| rules.hiding_file(c, &a.names).map(|line| (c.path.clone(), line))),
                )
                .take(60)
                .collect();
            hidden.sort_by_key(|(_, line)| *line);
            for (label, line) in hidden {
                list = list.push(entry(label, tf!("Ignored by rule {line}", line = line + 1), Message::OpenRules));
            }
        }
        if library.settings.ignored.is_empty() && rules.is_empty() {
            list = list.push(
                text(t!("Nothing ignored yet. Ignore a conflict from its action bar."))
                    .size(13)
                    .color(c(p.muted)),
            );
        }
        container(
            column![
                row![
                    text(t!("Ignored")).size(20),
                    space().width(Fill),
                    button(text(t!("Edit rules…")).size(13))
                        .padding([8, 14])
                        .on_press_maybe(self.analysis.is_some().then_some(Message::OpenRules))
                        .style(move |_, s| pill(p.container_high, p.on_window, s))
                ]
                .align_y(iced::Center),
                text(t!("What keeps conflicts out of the queue: single conflicts, whole folders, and ignore rules."))
                    .size(13)
                    .color(c(p.muted)),
                scrollable(list).height(Fill)
            ]
            .spacing(12)
            .max_width(760),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| card(p))
        .into()
    }
}

/// Reads every version of object `i`, and the base game's. Blocking.
fn load_versions(a: &Analysis, i: usize, game_dir: Option<PathBuf>) -> Versions {
    let c = &a.report.objects[i];
    let origins: Vec<(usize, (String, String, PathBuf, String))> = c
        .definitions
        .iter()
        .filter_map(|d| {
            Some((
                d.mod_position,
                (
                    a.ids[d.mod_position].clone(),
                    a.names[d.mod_position].clone(),
                    a.roots[d.mod_position].clone()?,
                    d.file.clone(),
                ),
            ))
        })
        .collect();
    let loaded = merge_dialog_load(&c.category, &c.key, game_dir.as_deref(), origins.iter().map(|(_, o)| o.clone()).collect());
    // Which source each read version is, to place the winner and positions.
    let positions: Vec<usize> = loaded
        .sources
        .iter()
        .map(|s| origins.iter().find(|(_, o)| o.1 == s.label && o.3 == s.file).map_or(0, |(p, _)| *p))
        .collect();
    let winner = c.winner().and_then(|(w, reason)| {
        let d = &c.definitions[w];
        loaded
            .sources
            .iter()
            .position(|s| s.file == d.file && s.label == a.names[d.mod_position])
            .map(|at| (at, reason))
    });
    let inline = inline_differences(a, &loaded.sources, &positions, winner.map(|(w, _)| w), game_dir.as_deref());
    Versions {
        item: Item::Object(i),
        vanilla: loaded.vanilla,
        sources: loaded.sources,
        positions,
        prints: loaded.prints,
        missing: loaded.missing,
        winner,
        inline,
    }
}

/// For each version, the inline scripts it and the version the game uses
/// differ on. The game's version stands for the merge as it starts. Blocking.
fn inline_differences(
    a: &Analysis,
    sources: &[Source],
    positions: &[usize],
    winner: Option<usize>,
    game_dir: Option<&std::path::Path>,
) -> Vec<Vec<InlineScriptComparison>> {
    let Some(winning) = winner.and_then(|w| sources.get(w)) else {
        return vec![Vec::new(); sources.len()];
    };
    // Any mod's scripts can be called from the merge, the one loaded last first.
    let mut left: Vec<(&str, &std::path::Path)> = a
        .roots
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(position, root)| Some((a.name(position), root.as_deref()?)))
        .collect();
    left.extend(game_dir.map(|dir| ("Vanilla", dir)));
    sources
        .iter()
        .enumerate()
        .map(|(n, source)| {
            if Some(n) == winner {
                return Vec::new();
            }
            let mut right: Vec<(&str, &std::path::Path)> = Vec::new();
            if let Some(&position) = positions.get(n)
                && let Some(Some(root)) = a.roots.get(position)
            {
                right.push((a.name(position), root.as_path()));
            }
            right.extend(game_dir.map(|dir| ("Vanilla", dir)));
            inline_scripts::find_comparisons(&winning.text, &left, &source.text, &right)
        })
        .collect()
}

/// Reads every mod's copy of overridden file `i`, and the base game's.
/// The last mod's copy is the one the game loads. Blocking.
fn load_file_versions(a: &Analysis, i: usize, game_dir: Option<PathBuf>) -> Versions {
    let f = &a.report.files[i];
    let read = |root: &std::path::Path| {
        std::fs::read(root.join(&f.path))
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim_start_matches('\u{feff}').to_owned())
    };
    let mut sources = Vec::new();
    let mut positions = Vec::new();
    let mut missing = Vec::new();
    for &m in &f.mods {
        match a.roots[m].as_deref().and_then(read) {
            Some(text) => {
                sources.push(Source {
                    label: a.names[m].clone(),
                    file: f.path.clone(),
                    text,
                });
                positions.push(m);
            }
            None => missing.push(a.names[m].clone()),
        }
    }
    let vanilla = game_dir.as_deref().and_then(read).map(|text| Source {
        label: "Vanilla".into(),
        file: f.path.clone(),
        text,
    });
    let mods: Vec<patch::SourceMod> = f
        .mods
        .iter()
        .filter_map(|&m| Some((a.ids[m].clone(), a.names[m].clone(), a.roots[m].clone()?)))
        .collect();
    let prints = patch::file_prints(&f.path, game_dir.as_deref(), &mods);
    let winner = (!sources.is_empty()).then(|| (sources.len() - 1, conflicts::Reason::LoadOrder));
    Versions {
        item: Item::File(i),
        vanilla,
        sources,
        positions,
        prints,
        missing,
        winner,
        inline: Vec::new(),
    }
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
        .style(move |_| container::Style {
            background: Some(Background::Color(alpha(p.accent, 0.14))),
            ..panel(p)
        })
        .into()
}

/// A banner for a validation problem the player has to decide about.
fn warning_banner<'a>(p: &'a Palette, message: String) -> Element<'a, Message> {
    container(
        row![icon(icons::WARNING, 20, p.warning), text(message).size(13).color(c(p.warning))]
            .spacing(12)
            .align_y(iced::Center),
    )
    .padding([14, 16])
    .width(Fill)
    .style(move |_| container::Style {
        background: Some(Background::Color(alpha(p.warning, 0.14))),
        ..panel(p)
    })
    .into()
}

/// The editor's text as merge lines: only the final newline is dropped,
/// blank lines in the middle stay part of the resolution.
fn edited_merge_lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

/// The line that stands for a folded run of `count` lines.
fn fold_marker(count: usize) -> String {
    tnf!(
        "⋯ {count} unchanged line · click to show",
        "⋯ {count} unchanged lines · click to show",
        count = count
    )
}

/// Computes one pane's diff, blocks and highlights. Called once per key by
/// [`State::pane_data_for`], not on every redraw: `hunks` is quadratic in
/// the number of lines and a large file has hundreds of them.
fn compute_pane_data(v: &Versions, n: usize, merge: &str, compare: Compare, ignore_spacing: bool) -> PaneData {
    let merge = edited_merge_lines(merge);
    // Source panes always show their own version. The dedicated pane after
    // them shows the live draft, so no mod's definition is hidden by it.
    let editable = n == editable_version(v);
    let lines: Vec<String> = if editable {
        merge.clone()
    } else {
        v.sources[n].text.lines().map(str::to_owned).collect()
    };
    let as_str: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut block = vec![None; lines.len()];
    let mut differs = vec![false; lines.len()];
    if editable {
        for other in &v.sources {
            let theirs: Vec<&str> = other.text.lines().collect();
            for h in hunks(&theirs, &merge, ignore_spacing) {
                h.dst.for_each(|l| differs[l] = true);
            }
        }
    } else {
        for (k, h) in hunks(&as_str, &merge, ignore_spacing).iter().enumerate() {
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
        for h in hunks(&as_str, &base, ignore_spacing) {
            h.src.for_each(|l| from_base[l] = true);
        }
        // Same change: every version changed a line from the base game into
        // this one. A lone brace says nothing, so it never counts.
        let changes: Vec<Vec<String>> = v
            .sources
            .iter()
            .map(|o| {
                let theirs: Vec<&str> = o.text.lines().collect();
                hunks(&theirs, &base, ignore_spacing)
                    .into_iter()
                    .flat_map(|h| theirs[h.src].iter().map(|x| x.trim_end().to_owned()).collect::<Vec<_>>())
                    .collect()
            })
            .collect();
        for (l, line) in lines.iter().enumerate().filter(|(l, _)| from_base[*l]) {
            let content = line.trim().trim_matches(['{', '}']).trim();
            shared[l] = !content.is_empty() && changes.iter().all(|c| c.iter().any(|x| x == line.trim_end()));
        }
    }
    let diff = if editable {
        Diff::default()
    } else {
        line_diff(&merge.join("\n"), &v.sources[n].text, ignore_spacing)
    };
    let base_diff = match &v.vanilla {
        Some(vanilla) if editable && base_mode => line_diff(&merge.join("\n"), &vanilla.text, ignore_spacing),
        _ => Diff::default(),
    };
    let fold_runs = if editable {
        Vec::new()
    } else {
        // What is tinted stays open, and so does what the selected
        // difference can light.
        let mut changed = if base_mode { from_base.clone() } else { differs.clone() };
        for h in &diff.hunks {
            changed[h.right.clone()].fill(true);
        }
        folding::runs(&changed)
    };
    PaneData {
        lines,
        block,
        differs,
        from_base,
        shared,
        diff,
        base_diff,
        fold_runs,
    }
}

/// Keeps the model's answer when validation rejected it, so the player can
/// review it or use it deliberately. The structured problems are added
/// when the summary doesn't already say them.
fn ai_draft(checked: ai::Checked) -> AiDraft {
    let problem = match &checked.script {
        Ok(_) => None,
        Err(summary) => Some(Rejection::from_checked(&checked, summary)),
    };
    let script = checked.script.unwrap_or(checked.merged.script);
    AiDraft {
        script,
        notes: checked.merged.notes,
        scripts: checked.scripts,
        problem,
    }
}

/// The base game's version, for reference: read-only and narrower.
fn base_pane<'a>(p: &'a Palette, vanilla: &'a Source, version: Option<&'a str>, pane: usize, width: Length) -> Element<'a, Message> {
    let rows = column(vanilla.text.lines().enumerate().map(|(k, line)| {
        row![
            text(format!("{:>3}", k + 1)).font(MONO).size(12).color(alpha(p.muted, 0.6)),
            text(line.replace('\t', "    "))
                .font(MONO)
                .size(12.5)
                .color(c(p.muted))
                .wrapping(text::Wrapping::None)
        ]
        .spacing(12)
        .height(20)
        .align_y(iced::Center)
        .into()
    }));
    container(
        column![
            container(
                row![
                    container(icon(icons::GAMES, 14, p.muted))
                        .padding([5, 7])
                        .style(move |_| surface(p.container_high, p.muted, 999.0)),
                    column![
                        text(t!("Base game")).size(14),
                        text(version.map_or_else(|| vanilla.file.clone(), |v| format!("Stellaris {v}")))
                            .font(MONO)
                            .size(11)
                            .color(c(p.muted))
                    ]
                    .spacing(2)
                    .width(Fill),
                ]
                .spacing(10)
                .align_y(iced::Center),
            )
            .padding(iced::Padding {
                top: 0.0,
                right: 14.0,
                bottom: 4.0,
                left: 20.0
            }),
            container(
                scrollable(container(rows).padding([8, 12]))
                    .id(pane_id(pane))
                    .on_scroll(move |viewport| Message::Scrolled(pane, viewport.absolute_offset().y))
                    .direction(scrollable::Direction::Both {
                        vertical: scrollable::Scrollbar::default(),
                        horizontal: scrollable::Scrollbar::default()
                    })
                    .width(Fill)
                    .height(Fill),
            )
            .width(Fill)
            .height(Fill),
        ]
        .spacing(6),
    )
    .padding([12, 0])
    .width(width)
    .height(Fill)
    .style(move |_| card(p))
    .into()
}

/// Takes diff hunk `hunk` of `other` into `merge` (Take Change).
fn take_change(merge: &str, other: &str, hunk: usize, ignore_spacing: bool) -> Option<String> {
    let d = line_diff(merge, other, ignore_spacing);
    let h = d.hunks.get(hunk)?;
    Some(diff::take(merge, other, h))
}

/// The blocks where `src` and `dst` differ, in order, by the longest
/// common run of lines. Trailing spaces don't count; indentation does, or
/// a nested `}` would match the object's closing one. With `ignore_spacing`
/// no spacing counts.
pub fn hunks<S: AsRef<str>>(src: &[&str], dst: &[S], ignore_spacing: bool) -> Vec<Hunk> {
    let (n, m) = (src.len(), dst.len());
    // Lines are compared as small ids, so the quadratic table below does
    // integer compares instead of string compares.
    let mut ids: HashMap<Cow<str>, u32> = HashMap::new();
    let src_ids: Vec<u32> = src
        .iter()
        .map(|l| {
            let next = ids.len() as u32;
            *ids.entry(compared(l, ignore_spacing)).or_insert(next)
        })
        .collect();
    let dst_ids: Vec<u32> = dst
        .iter()
        .map(|l| {
            let next = ids.len() as u32;
            *ids.entry(compared(l.as_ref(), ignore_spacing)).or_insert(next)
        })
        .collect();
    let same = |i: usize, j: usize| src_ids[i] == dst_ids[j];
    // lcs[i * (m + 1) + j]: the longest common run of src[i..] and dst[j..].
    let w = m + 1;
    let mut lcs = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i * w + j] = if same(i, j) {
                lcs[(i + 1) * w + j + 1] + 1
            } else {
                lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
            };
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
        if j < m && (i == n || lcs[i * w + j + 1] >= lcs[(i + 1) * w + j]) {
            j += 1;
        } else {
            i += 1;
        }
    }
    if let Some((si, sj)) = open {
        out.push(Hunk { src: si..n, dst: sj..m });
    }
    balance(out, src, dst, ignore_spacing)
}

/// What two lines are compared by.
fn compared(line: &str, ignore_spacing: bool) -> Cow<'_, str> {
    if ignore_spacing {
        Cow::Owned(line.split_whitespace().collect::<Vec<_>>().join(" "))
    } else {
        Cow::Borrowed(line.trim_end())
    }
}

/// The line diff between two texts as the player has chosen to compare them.
/// Lines are compared as [`hunks`] does, so both find the same differences.
fn line_diff(merge: &str, other: &str, ignore_spacing: bool) -> Diff {
    if ignore_spacing {
        return diff::lines(merge, other, true);
    }
    // Each line keeps its own newline: joining would lose a trailing blank line.
    let trimmed = |text: &str| text.lines().flat_map(|line| [line.trim_end(), "\n"]).collect::<String>();
    diff::lines(&trimmed(merge), &trimmed(other), false)
}

/// Widens each block until its braces balance on both sides, so a block
/// is whole objects: the diff alone would leave a block's closing `}`
/// out, since another block's `}` matches it, and adding the block would
/// then land inside the merge's next object. Blocks that come to touch
/// are joined.
fn balance<S: AsRef<str>>(hunks: Vec<Hunk>, src: &[&str], dst: &[S], ignore_spacing: bool) -> Vec<Hunk> {
    let depth = |lines: &mut dyn Iterator<Item = &str>| -> i32 {
        lines
            .map(|l| l.split('#').next().unwrap_or(""))
            .map(|l| l.matches('{').count() as i32 - l.matches('}').count() as i32)
            .sum()
    };
    let same = |i: usize, j: usize| compared(src[i], ignore_spacing) == compared(dst[j].as_ref(), ignore_spacing);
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
        Status::Stale => (t!("Out of date"), p.warning),
        Status::Done => (t!("Done"), p.success),
        Status::Ignored => (t!("Ignored"), p.muted),
    }
}

/// Every ignored conflict of the scan, and what hides it.
fn ignored_items(a: &Analysis, ignores: &Ignores) -> HashMap<Item, Why> {
    let why = |item_key: String, folder_key: String, rule: Option<usize>, dependencies: bool| {
        if ignores.keys.contains(&item_key) {
            Some(Why::Item)
        } else if ignores.keys.contains(&folder_key) {
            Some(Why::Folder)
        } else if let Some(line) = rule {
            Some(Why::Rule(line))
        } else {
            dependencies.then_some(Why::Dependencies)
        }
    };
    let objects = a.report.objects.iter().enumerate().filter_map(|(i, c)| {
        let by = why(
            scan::object_key(&c.category, &c.key),
            scan::objects_folder_key(&c.category),
            ignores.rules.hiding_object(c, ignores.names),
            ignores.dependencies.is_some_and(|d| c.builds_on_dependencies(d)),
        )?;
        Some((Item::Object(i), by))
    });
    let files = a.report.files.iter().enumerate().filter_map(|(i, c)| {
        let by = why(
            scan::file_key(&c.path),
            scan::files_folder_key(scan::file_folder(&c.path)),
            ignores.rules.hiding_file(c, ignores.names),
            ignores.dependencies.is_some_and(|d| c.builds_on_dependencies(d)),
        )?;
        Some((Item::File(i), by))
    });
    objects.chain(files).collect()
}

/// What each queue row says about its conflict, for a scan.
fn describe(a: &Analysis) -> HashMap<Item, RowLabel> {
    let label = |positions: Vec<usize>, winner: Option<usize>, hover: String| {
        let names: Vec<&str> = positions.iter().map(|&m| a.names[m].as_str()).collect();
        let mods = if names.len() > 3 {
            tf!("{names} and {count} more", names = names[..3].join(", "), count = names.len() - 3)
        } else {
            names.join(", ")
        };
        RowLabel {
            mods,
            winner: winner.map(|m| a.names[m].clone()),
            hover,
        }
    };
    let objects = a.report.objects.iter().enumerate().map(|(i, c)| {
        let hover = c
            .definitions
            .iter()
            .map(|d| tf!("{name}: {file}", name = a.names[d.mod_position].as_str(), file = d.file.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
        (
            Item::Object(i),
            label(
                mods_of_object(c).into_iter().collect(),
                c.winner().map(|(w, _)| c.definitions[w].mod_position),
                hover,
            ),
        )
    });
    let files = a.report.files.iter().enumerate().map(|(i, c)| {
        let hover = std::iter::once(c.path.clone())
            .chain(c.mods.iter().map(|&m| a.names[m].clone()))
            .collect::<Vec<_>>()
            .join("\n");
        (Item::File(i), label(c.mods.clone(), c.mods.last().copied(), hover))
    });
    objects.chain(files).collect()
}

/// The line under a row's title: the mods, and where the conflict stands.
fn subtitle(label: &RowLabel, status: Status, why: Option<Why>) -> String {
    let mods = label.mods.as_str();
    match status {
        Status::Ignored => match why {
            Some(Why::Rule(line)) => tf!("{mods} · ignored by rule {line}", mods = mods, line = line + 1),
            Some(Why::Dependencies) => tf!("{mods} · a patch of its dependency", mods = mods),
            Some(Why::Folder) => tf!("{mods} · ignored with its folder", mods = mods),
            _ => tf!("{mods} · ignored", mods = mods),
        },
        Status::Stale => tf!("{mods} · merge out of date", mods = mods),
        Status::Done => tf!("{mods} · saved to patch", mods = mods),
        Status::Simple => tf!("{mods} · simple, no AI needed", mods = mods),
        Status::NeedsMerge | Status::File => match &label.winner {
            Some(name) => tf!("{mods} · {name} wins", mods = mods, name = name.as_str()),
            None => label.mods.clone(),
        },
    }
}

/// Whether the search (lowercase) finds the conflict by its name, folder or path.
fn matches_search(a: &Analysis, item: Item, query: &str) -> bool {
    query.is_empty()
        || match item {
            Item::Object(i) => {
                let c = &a.report.objects[i];
                c.key.to_lowercase().contains(query) || c.category.to_lowercase().contains(query)
            }
            Item::File(i) => a.report.files[i].path.to_lowercase().contains(query),
        }
}

fn placeholder<'a>(p: &'a Palette, title: String, about: String) -> Element<'a, Message> {
    container(column![text(title).size(20), text(about).size(13).color(c(p.muted))].spacing(8).max_width(640))
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| card(p))
        .into()
}

/// A mod's name short enough for a button.
fn short(name: &str) -> String {
    let first: Vec<&str> = name.split_whitespace().take(2).collect();
    let s = first.join(" ");
    if s.len() < name.len() {
        format!("{}…", s.trim_end_matches(['\'', 's']))
    } else {
        s
    }
}

#[cfg(test)]
mod tests;
