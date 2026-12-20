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

mod ai_ui;
mod diff_panes;
mod folding;
mod images;
mod views;

use ai_ui::*;
use diff_panes::*;
pub(crate) use diff_panes::{clamp_top, counterpart, rebuilt};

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
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, text_editor, text_input};
use iced::{Background, Border, Color, Element, Fill, Length, Point, Shadow, Task, Vector};

use crate::clausewitz_highlight::{self, ClausewitzHighlighter, ClausewitzSettings};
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
    /// Previously ignored, but a mod update touched it since.
    Changed,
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

/// Active tab in the Focused (single-source) workbench layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceTab {
    Vanilla,
    Mod(usize),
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

fn patch_search_id() -> iced::widget::Id {
    iced::widget::Id::new("patch-search")
}

fn source_tabs_id() -> iced::widget::Id {
    iced::widget::Id::new("conflicts-source-tabs")
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PatchEntryId {
    Object(String, String, String),
    File(String),
}

impl PatchEntryId {
    fn as_entry(&self) -> (Option<(String, String)>, String) {
        match self {
            Self::Object(category, key, file) => (Some((category.clone(), key.clone())), file.clone()),
            Self::File(path) => (None, path.clone()),
        }
    }

    fn object(&self) -> Option<(String, String)> {
        match self {
            Self::Object(category, key, _) => Some((category.clone(), key.clone())),
            Self::File(_) => None,
        }
    }

    fn path(&self) -> &str {
        match self {
            Self::Object(_, _, file) => file,
            Self::File(path) => path,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PatchFilter {
    #[default]
    All,
    Outdated,
    UpToDate,
    Files,
    Mod(String),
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

fn prepare_vanilla_fios_fix(
    library: &Library,
    analysis: &Analysis,
    item: &drukhal_core::merge::vanilla_fios::VanillaWinsFios,
) -> Result<(String, Vec<Print>), String> {
    use drukhal_core::merge::{source, validate};
    let mod_root = analysis
        .roots
        .get(item.mod_position)
        .and_then(|r| r.as_deref())
        .ok_or_else(|| tf!("Could not read “{mod_name}” from disk", mod_name = item.mod_name.as_str()))?;
    let mod_path = source::contained(mod_root, &item.mod_file).ok_or_else(|| tf!("Unsafe mod file path: {file}", file = item.mod_file.as_str()))?;
    let mod_bytes = std::fs::read(&mod_path).map_err(|e| {
        tf!(
            "Could not read {file} from “{mod_name}”: {error}",
            file = item.mod_file.as_str(),
            mod_name = item.mod_name.as_str(),
            error = e
        )
    })?;
    let mod_src = String::from_utf8_lossy(&mod_bytes);
    let mod_text = source::extract(&item.category, &item.key, mod_src.trim_start_matches('\u{feff}')).ok_or_else(|| {
        tf!(
            "Could not find {category}/{key} in {file}",
            category = item.category.as_str(),
            key = item.key.as_str(),
            file = item.mod_file.as_str()
        )
    })?;

    let mut prints = Vec::with_capacity(2);
    if let Some(game_dir) = library.game_dir()
        && let Some(vanilla_path) = source::contained(&game_dir, &item.vanilla_file)
        && let Ok(vanilla_bytes) = std::fs::read(&vanilla_path)
    {
        let vanilla_src = String::from_utf8_lossy(&vanilla_bytes);
        if let Some(vanilla_text) = source::extract(&item.category, &item.key, vanilla_src.trim_start_matches('\u{feff}')) {
            prints.push(Print::new(patch::VANILLA, "Vanilla", &item.vanilla_file, &vanilla_text));
        }
    }
    prints.push(Print::new(&item.mod_id, &item.mod_name, &item.mod_file, &mod_text));

    let checked = validate::validate_object_since(&item.category, &item.key, &mod_text, None, &[], &[], None);
    if let Some(err) = checked.error_summary() {
        return Err(tf!(
            "Cannot save {category}/{key}: {error}",
            category = item.category.as_str(),
            key = item.key.as_str(),
            error = err
        ));
    }
    Ok((checked.normalized, prints))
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
        keyboard::Key::Named(keyboard::key::Named::ArrowDown) => Some(Message::PatchStep(1)),
        keyboard::Key::Named(keyboard::key::Named::ArrowUp) => Some(Message::PatchStep(-1)),
        keyboard::Key::Named(keyboard::key::Named::Enter) => Some(Message::PatchOpenFocused),
        keyboard::Key::Named(keyboard::key::Named::Delete) => Some(Message::PatchRemoveFocused),
        _ => None,
    }
}

pub struct State {
    analysis: Option<Arc<Analysis>>,
    scanning: bool,
    /// The conflicts not ignored (and the ignored ones too, while Show
    /// Ignored is on), in the scan's order.
    queue: Vec<Item>,
    /// Every ignored conflict of the scan and what hides it.
    ignored: HashMap<Item, Why>,
    /// Current fingerprints of individually ignored conflicts from the last
    /// scan (plus items ignored since), for comparing against stored baselines.
    scanned_ignored_prints: BTreeMap<String, Vec<Print>>,
    /// Ignored conflicts whose sources changed since they were ignored, with
    /// why they resurfaced.
    changed_ignored: HashMap<Item, Vec<String>>,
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
    /// Whether the left conflicts queue panel is collapsed (Focused -> Expanded on Ctrl+B).
    queue_collapsed: bool,
    /// Which tab is active in Focused single-source view.
    source_tab: SourceTab,
    /// Whether extended AI merge reasoning/notes are expanded in the draft strip.
    ai_notes_expanded: bool,
    /// Read-only buffer for the Vanilla (Base) source tab when present.
    vanilla_editor: code_editor::Content,
    smart_merge: Option<SmartMergeSheet>,
    flip_order: Option<FlipOrderSheet>,
    vanilla_fios_open: bool,
    merging_simple: bool,
    /// A Merge All with AI is open or running; only one at a time.
    merge_all_busy: bool,
    catalog: crate::catalog_view::State,
    /// Awaiting confirmation to delete every merge from the patch.
    confirm_clear_patch: bool,
    patch_search: String,
    patch_filter: PatchFilter,
    patch_selected: HashSet<PatchEntryId>,
    patch_peek: Option<PatchEntryId>,
    patch_focus: Option<PatchEntryId>,
    patch_undo_available: bool,
    patch_up_to_date_open: bool,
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
    Scanned(Arc<Analysis>, Option<Arc<BTreeMap<String, Vec<Print>>>>),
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
    OpenInline(usize, usize),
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
    /// Re-ignore a resurfaced conflict using its current fingerprints.
    Reignore(Item),
    /// Jump to the next resurfaced ignored conflict in the queue.
    NextChangedIgnored,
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
    RestoreAllIgnored,
    /// Resolve every simple conflict not merged yet, as its verdict says.
    MergeSimple,
    SimpleReady(Arc<Vec<Resolution>>),
    /// Patches view actions, by index into the library's stale list or,
    /// for removal, the merge itself.
    RemoveMerge(Option<(String, String)>, String),
    AskClearPatch,
    ConfirmClearPatch,
    CancelClearPatch,
    PatchSearch(String),
    PatchFilter(PatchFilter),
    PatchToggleSelect(PatchEntryId),
    PatchClearSelection,
    PatchRemoveSelected,
    PatchKeepSelected,
    PatchPeek(PatchEntryId),
    PatchClosePeek,
    PatchUndo,
    PatchToggleUpToDate,
    PatchStep(i32),
    PatchOpenFocused,
    PatchRemoveFocused,
    KeepMerge(usize),
    UpdatePick(usize),
    /// Open a merge from the patch in the queue.
    OpenMerge(Option<(String, String)>, String),
    Catalog(crate::catalog_view::Message),
    OpenWhiteboard,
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
    /// Collapse or expand the conflicts queue panel (`Ctrl+B`).
    ToggleQueue,
    /// Switch active tab in Focused source viewer.
    SelectSourceTab(SourceTab),
    /// Scroll the horizontal source tab strip by a pixel delta.
    ScrollSourceTabs(f32),
    /// Apply the hunk at `shown_line` in read-only source pane `source_idx`.
    InlineHunkAction(usize, usize),
    /// Expand or collapse AI notes inside the draft review strip.
    ToggleAiNotes,
    /// Read-only selection/scroll actions inside the Vanilla tab editor.
    VanillaAction(text_editor::Action),
    /// Open the deterministic field-level Smart Merge sheet for this conflict.
    OpenSmartMerge,
    /// Pick a side for one field in the Smart Merge sheet.
    SmartMergeChoice(String, drukhal_core::merge::smart_merge::FieldChoice),
    /// Write the assembled Smart Merge result into the draft pane.
    ApplySmartMerge,
    /// Dismiss the Smart Merge sheet.
    CloseSmartMerge,
    /// Open a guarded Flip-Order dry-run preview for a Tier-1 file conflict.
    OpenFlipOrder {
        path: String,
        mover_pos: usize,
        anchor_pos: usize,
    },
    FlipOrderDone(u64, Option<drukhal_core::merge::whatif::WhatIfReport>),
    ApplyFlipOrder,
    CloseFlipOrder,
    OpenVanillaFios,
    CloseVanillaFios,
    FixVanillaFios(usize),
    FixAllVanillaFios,
    OpenVanillaFiosConflict(usize),
    /// Close whatever a tool has open over the page.
    CloseSheet,
}

#[derive(Debug, Clone)]
struct SmartMergeSheet {
    category: String,
    key: String,
    left_label: String,
    right_label: String,
    preview: drukhal_core::merge::smart_merge::MergePreview,
    choices: HashMap<String, drukhal_core::merge::smart_merge::FieldChoice>,
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct FlipOrderSheet {
    path: String,
    mover_name: String,
    anchor_name: String,
    loading: bool,
    run: u64,
    report: Option<drukhal_core::merge::whatif::WhatIfReport>,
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
            scanned_ignored_prints: BTreeMap::new(),
            changed_ignored: HashMap::new(),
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
            queue_collapsed: false,
            source_tab: SourceTab::Mod(0),
            ai_notes_expanded: false,
            vanilla_editor: code_editor::Content::new(),
            smart_merge: None,
            flip_order: None,
            vanilla_fios_open: false,
            merging_simple: false,
            merge_all_busy: false,
            catalog: crate::catalog_view::State::new(),
            confirm_clear_patch: false,
            patch_search: String::new(),
            patch_filter: PatchFilter::All,
            patch_selected: HashSet::new(),
            patch_peek: None,
            patch_focus: None,
            patch_undo_available: false,
            patch_up_to_date_open: true,
            ignore_rules: crate::ignore_rules_view::State::new(),
            behind: crate::behind_view::State::new(),
            order: crate::order_check_view::State::new(),
            script: crate::script_check_view::State::new(),
        }
    }

    /// Whether a conflict scan has completed.
    pub fn has_scan(&self) -> bool {
        self.analysis.is_some()
    }

    /// Summary of any game update comparison from the Behind view.
    pub fn behind_summary(&self, library: &Library) -> Option<(Option<(String, String)>, usize)> {
        self.behind.summary(library)
    }

    /// Count of unignored live script issues from the Script Check view.
    pub fn vanilla_fios(&self) -> &[drukhal_core::merge::vanilla_fios::VanillaWinsFios] {
        self.analysis.as_deref().map_or(&[], |a| &a.vanilla_fios)
    }

    pub fn script_issue_count(&self, library: &Library) -> Option<usize> {
        self.script.issue_count(library)
    }

    /// Count of unignored override script-impact findings, if analyzed.
    pub fn impact_findings_count(&self, library: &Library) -> Option<usize> {
        self.script.impact_count(&library.settings.ignored)
    }

    /// Switches to `view` and ensures its data is loaded (scanning first if stale).
    pub fn open_view(&mut self, library: &mut Library, view: View) -> Task<Message> {
        self.view = view;
        self.confirm_clear_patch = false;
        if self.stale(library) { self.scan(library) } else { self.load_tool(library) }
    }

    /// Switches to the Queue view with the vanilla-wins FIOS inspector open.
    pub fn open_vanilla_fios(&mut self, library: &mut Library) -> Task<Message> {
        self.vanilla_fios_open = true;
        self.open_view(library, View::Queue)
    }

    /// Switches to the Patch view filtered to outdated merges.
    pub fn open_patch_outdated(&mut self, library: &mut Library) -> Task<Message> {
        self.patch_filter = PatchFilter::Outdated;
        self.patch_search.clear();
        self.patch_peek = None;
        self.open_view(library, View::Patches)
    }

    /// Switches to the Patch view focused and peeking at a specific patch entry.
    pub fn open_patch_entry(&mut self, library: &mut Library, object: Option<(String, String)>, file: String) -> Task<Message> {
        self.patch_filter = PatchFilter::All;
        self.patch_search = object.as_ref().map(|(_, k)| k.clone()).unwrap_or_else(|| file.clone());
        self.patch_up_to_date_open = true;
        let id = match object {
            Some((c, k)) => PatchEntryId::Object(c, k, file),
            None => PatchEntryId::File(file),
        };
        self.patch_focus = Some(id.clone());
        self.patch_peek = Some(id);
        self.open_view(library, View::Patches)
    }

    pub fn mark_patch_undo_available(&mut self) {
        self.patch_undo_available = true;
    }

    /// Whether the last scan no longer describes the load order.
    pub fn stale(&self, library: &Library) -> bool {
        !self.scanning && self.analysis.as_ref().is_none_or(|a| a.revision != library.state.revision)
    }

    pub fn has_sheet(&self) -> bool {
        self.ignore.is_some()
            || self.inline_open.is_some()
            || self.smart_merge.is_some()
            || self.flip_order.is_some()
            || self.vanilla_fios_open
            || self.patch_peek.is_some()
            || self.ignore_rules.has_sheet()
            || self.behind.has_sheet()
    }

    /// Whether the current view has a field the keyboard is typing in, so
    /// the app's shortcuts stay out of the way.
    pub fn takes_text_input(&self) -> bool {
        self.editing || matches!(self.view, View::Behind | View::Script | View::Lookup) || self.ignore_rules.takes_text_input()
    }

    /// Whether a key's action applies now. The chords work while typing in the
    /// merge, but not behind a tool's page, where they would act on a
    /// conflict out of sight; rescanning and looking up work anywhere. With
    /// `typing`, the merge draft is the only text field a chord may use.
    pub fn accepts(&self, message: &Message, typing: bool) -> bool {
        let free = !typing || self.editing;
        match message {
            Message::Scan | Message::View(_) => free,
            Message::PatchStep(_) | Message::PatchOpenFocused | Message::PatchRemoveFocused => free && self.view == View::Patches,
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
                self.confirm_clear_patch = false;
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
            Message::Scanned(analysis, precomputed_prints) => {
                self.scanning = false;
                library.analysis = Some(analysis.clone());
                library.check_stale();
                let current_prints = match precomputed_prints {
                    Some(prints) => (*prints).clone(),
                    None => scan::collect_ignored_prints(&analysis, &library.settings.ignored),
                };
                if scan::seed_missing_ignored_prints(&library.settings.ignored, &mut library.settings.ignored_prints, &current_prints)
                    && let Err(e) = library.save_settings()
                {
                    drukhal_core::diagnostics::log!("settings", "Could not save baseline fingerprints for ignored conflicts: {e}");
                }
                self.scanned_ignored_prints = current_prints;
                self.mod_filter = surviving_filter(self.mod_filter.take(), &analysis.ids);
                self.labels = describe(&analysis);
                self.folder_menu = None;
                if analysis.vanilla_fios.is_empty() {
                    self.vanilla_fios_open = false;
                }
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
                    self.vanilla_editor = versions
                        .vanilla
                        .as_ref()
                        .map_or_else(code_editor::Content::new, |v| code_editor::Content::with_text(&v.text));
                    let preferred = (0..versions.sources.len()).find(|&i| Some(i) != versions.winner.map(|(w, _)| w)).unwrap_or(0);
                    self.source_tab = SourceTab::Mod(preferred);
                    self.ai_notes_expanded = false;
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
            Message::OpenInline(n, at) => {
                if self
                    .versions
                    .as_ref()
                    .is_some_and(|v| v.inline.get(n).is_some_and(|scripts| at < scripts.len()))
                {
                    self.show_inline(n, at);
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
                        match drukhal_core::merge_dialog::validate_with_sources(&c.category, &c.key, &text, versions.vanilla.as_ref(), &versions.sources) {
                            Err(e) => Err(e),
                            Ok(script) => {
                                if let Some(winner) = drukhal_core::merge::validate::redundant_winner_label(&c.category, &script, &versions.sources) {
                                    Ok(tf!("Skipped: {name} already wins with this definition", name = winner))
                                } else {
                                    match &self.ai_scripts {
                                        Some(scripts) => library.save_merge_with_scripts(&c.category, &c.key, &script, versions.prints.clone(), scripts),
                                        None => library.save_merge(&c.category, &c.key, &script, versions.prints.clone()),
                                    }
                                }
                            }
                        }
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
                        if !self.changed_ignored.is_empty() {
                            self.rebuild(library);
                        }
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
                if let Some(winner) = drukhal_core::merge::validate::redundant_winner_label(&c.category, &source.text, &versions.sources) {
                    notice = Some((tf!("Skipped: {name} already wins with this definition", name = winner), false));
                    return (self.next_open(library), notice);
                }
                match library.save_merge(&c.category, &c.key, &source.text, versions.prints.clone()) {
                    Ok(message) => {
                        notice = Some((message, false));
                        if !self.changed_ignored.is_empty() {
                            self.rebuild(library);
                        }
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
                            if !self.changed_ignored.is_empty() {
                                self.rebuild(library);
                            }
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
            Message::Reignore(item) => {
                if let (Some(a), Some(key)) = (self.analysis.as_deref(), self.ignore_key(item)) {
                    let prints = self.prints_for_item(a, item);
                    if !prints.is_empty() {
                        self.scanned_ignored_prints.insert(key.clone(), prints.clone());
                    }
                    if let Err(e) = library.ignore_with_prints(key, prints) {
                        notice = Some((e, true));
                    }
                    return (self.rebuild_advancing(library), notice);
                }
                Task::none()
            }
            Message::NextChangedIgnored => {
                self.view = View::Queue;
                self.filter = Filter::All;
                self.mod_filter = None;
                self.search.clear();
                self.refresh_picker();
                self.regroup();
                let standing = self.standings(library);
                let is_changed = |item: Item| standing.get(&item).copied() == Some(Status::Changed);
                let start = self.selected.and_then(|s| self.listing.iter().position(|&i| i == s)).map_or(0, |p| p + 1);
                let n = self.listing.len();
                if let Some(next) = (0..n).map(|k| self.listing[(start + k) % n.max(1)]).find(|&i| is_changed(i)) {
                    self.inspecting = false;
                    return (self.select(library, next), notice);
                }
                Task::none()
            }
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
                    Ok(done) => {
                        self.patch_undo_available = true;
                        (done, false)
                    }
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
                    Ok(done) => {
                        self.patch_undo_available = true;
                        self.patch_selected.clear();
                        (done, false)
                    }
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
                    if let Err(e) = self.reset_unignored_keys(library) {
                        notice = Some((e, true));
                    }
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
                        Some(Scope::Key { key, .. }) if scan::is_tracked_ignore_key(&key) => {
                            let prints = match (self.analysis.as_deref(), self.selected) {
                                (Some(a), Some(item)) if self.ignore_key(item).as_deref() == Some(key.as_str()) => {
                                    let prints = self.prints_for_item(a, item);
                                    if !prints.is_empty() {
                                        self.scanned_ignored_prints.insert(key.clone(), prints.clone());
                                    }
                                    prints
                                }
                                _ => Vec::new(),
                            };
                            library.ignore_with_prints(key, prints)
                        }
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
                } else if let Err(e) = self.reset_unignored_keys(library) {
                    notice = Some((e, true));
                }
                self.rebuild(library);
                Task::none()
            }
            Message::RestoreAllIgnored => {
                match library.restore_all_ignored() {
                    Ok(()) => notice = Some((t!("All ignored conflicts restored"), false)),
                    Err(e) => notice = Some((e, true)),
                }
                self.rebuild(library);
                Task::none()
            }
            Message::MergeSimple => self.merge_simple(library),
            Message::Catalog(m) => {
                let (task, n) = self.catalog.update(library, m);
                notice = n;
                task.map(Message::Catalog)
            }
            Message::OpenWhiteboard => {
                self.view = View::Lookup;
                self.catalog.open_whiteboard(library).map(Message::Catalog)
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
                if let Some((cat, key, file)) = self.script.take_open_conflict()
                    && let Some(item) = self.analysis.as_ref().and_then(|a| {
                        a.report
                            .objects
                            .iter()
                            .position(|o| o.category == cat && o.key == key)
                            .map(Item::Object)
                            .or_else(|| {
                                file.as_deref()
                                    .and_then(|cf| a.report.files.iter().position(|fc| fc.path == cf))
                                    .map(Item::File)
                            })
                    })
                {
                    self.view = View::Queue;
                    let select_task = self.select(library, item);
                    Task::batch([task.map(Message::Script), select_task])
                } else {
                    task.map(Message::Script)
                }
            }
            Message::OpenSmartMerge => {
                let (Some(a), Some(v)) = (&self.analysis, &self.versions) else {
                    return (Task::none(), None);
                };
                let Item::Object(i) = v.item else {
                    return (Task::none(), None);
                };
                if v.sources.len() < 2 {
                    return (Task::none(), None);
                }
                let c = &a.report.objects[i];
                let left_idx = v.sources.len() - 2;
                let right_idx = v.sources.len() - 1;
                let left_src = &v.sources[left_idx];
                let right_src = &v.sources[right_idx];
                let left_file = a
                    .roots
                    .get(v.positions[left_idx])
                    .and_then(Option::as_deref)
                    .and_then(|root| drukhal_core::merge::source::contained(root, &left_src.file))
                    .and_then(|p| std::fs::read(p).ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let right_file = a
                    .roots
                    .get(v.positions[right_idx])
                    .and_then(Option::as_deref)
                    .and_then(|root| drukhal_core::merge::source::contained(root, &right_src.file))
                    .and_then(|p| std::fs::read(p).ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let has_replace = !a.report.replace_path_mods(&c.category).is_empty();
                let base_text = if has_replace { None } else { v.vanilla.as_ref().map(|s| s.text.as_str()) };
                let preview = drukhal_core::merge::smart_merge::preview(
                    &c.category,
                    &c.key,
                    &left_src.text,
                    &right_src.text,
                    base_text,
                    left_file.as_deref(),
                    right_file.as_deref(),
                );
                let choices = preview.fields.iter().map(|f| (f.key.clone(), f.default_choice)).collect();
                self.smart_merge = Some(SmartMergeSheet {
                    category: c.category.clone(),
                    key: c.key.clone(),
                    left_label: left_src.label.clone(),
                    right_label: right_src.label.clone(),
                    preview,
                    choices,
                    error: None,
                });
                Task::none()
            }
            Message::SmartMergeChoice(field_key, choice) => {
                if let Some(sheet) = &mut self.smart_merge {
                    sheet.choices.insert(field_key, choice);
                    sheet.error = None;
                }
                Task::none()
            }
            Message::ApplySmartMerge => {
                let Some(sheet) = self.smart_merge.clone() else {
                    return (Task::none(), None);
                };
                match drukhal_core::merge::smart_merge::assemble(&sheet.preview, &sheet.choices, &sheet.category, &sheet.key) {
                    Ok(assembled) => {
                        self.undo.push(self.merged.clone());
                        self.merged = Some(edited_merge_lines(&assembled));
                        self.editing = true;
                        self.merge_editor = code_editor::Content::with_text(&self.merge_lines().join("\n"));
                        self.smart_merge = None;
                        self.refocus();
                        notice = Some((t!("Smart Merge result placed in draft. Review and save."), false));
                    }
                    Err(e) => {
                        if let Some(s) = &mut self.smart_merge {
                            s.error = Some(e);
                        }
                    }
                }
                Task::none()
            }
            Message::CloseSmartMerge => {
                self.smart_merge = None;
                Task::none()
            }
            Message::OpenFlipOrder { path, mover_pos, anchor_pos } => {
                let Some(a) = &self.analysis else {
                    return (Task::none(), None);
                };
                let (Some(mover_id), Some(anchor_id)) = (a.ids.get(mover_pos).cloned(), a.ids.get(anchor_pos).cloned()) else {
                    return (Task::none(), None);
                };
                let mover_name = a.names.get(mover_pos).cloned().unwrap_or_default();
                let anchor_name = a.names.get(anchor_pos).cloned().unwrap_or_default();
                let run = self.flip_order.as_ref().map_or(1, |s| s.run.wrapping_add(1));
                self.flip_order = Some(FlipOrderSheet {
                    path,
                    mover_name,
                    anchor_name,
                    loading: true,
                    run,
                    report: None,
                });
                let mods = library.state.mods.clone();
                let enabled = library.state.enabled.clone();
                let languages = library.settings.game.languages(&library.user_dir);
                let version = library.game.as_ref().and_then(|g| g.version.clone());
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            let cache_path = drukhal_core::merge::scan_cache::ScanCache::path();
                            let mut cache = drukhal_core::merge::scan_cache::ScanCache::load(&cache_path);
                            let report = drukhal_core::merge::whatif::preview_flip_order(
                                &mods,
                                &enabled,
                                &mover_id,
                                &anchor_id,
                                &languages,
                                version.as_deref(),
                                &mut cache,
                            );
                            let _ = cache.save(&cache_path);
                            report
                        })
                        .await
                        .ok()
                        .flatten()
                    },
                    move |report| Message::FlipOrderDone(run, report),
                )
            }
            Message::FlipOrderDone(run, report) => {
                if let Some(sheet) = &mut self.flip_order
                    && sheet.run == run
                {
                    sheet.loading = false;
                    sheet.report = report;
                }
                Task::none()
            }
            Message::ApplyFlipOrder => {
                let Some(report) = self.flip_order.take().and_then(|s| s.report) else {
                    return (Task::none(), None);
                };
                if !library.state.reorder(report.proposed_order) {
                    return (Task::none(), Some((t!("Order already matches preview."), false)));
                }
                library.state.pin_patch();
                library.recheck();
                match library.save() {
                    Ok(msg) => {
                        notice = Some((msg, false));
                        self.scan(library)
                    }
                    Err(e) => {
                        notice = Some((e, true));
                        Task::none()
                    }
                }
            }
            Message::CloseFlipOrder => {
                self.flip_order = None;
                Task::none()
            }
            Message::OpenVanillaFios => {
                self.vanilla_fios_open = true;
                Task::none()
            }
            Message::CloseVanillaFios => {
                self.vanilla_fios_open = false;
                Task::none()
            }
            Message::OpenVanillaFiosConflict(obj_idx) => {
                self.vanilla_fios_open = false;
                return self.update(library, Message::Select(Item::Object(obj_idx)));
            }
            Message::FixVanillaFios(idx) => {
                let Some(analysis) = self.analysis.clone() else {
                    return (Task::none(), None);
                };
                let Some(item) = analysis.vanilla_fios.get(idx) else {
                    return (Task::none(), None);
                };
                if library.merged(&item.category, &item.key) {
                    notice = Some((tf!("{key} is already saved in the merged patch", key = item.key.as_str()), false));
                } else {
                    match prepare_vanilla_fios_fix(library, &analysis, item) {
                        Ok((script, prints)) => match library.save_merge(&item.category, &item.key, &script, prints) {
                            Ok(message) => {
                                notice = Some((message, false));
                                if !self.changed_ignored.is_empty() {
                                    self.rebuild(library);
                                }
                            }
                            Err(e) => {
                                notice = Some((e, true));
                            }
                        },
                        Err(e) => {
                            notice = Some((e, true));
                        }
                    }
                }
                Task::none()
            }
            Message::FixAllVanillaFios => {
                let Some(analysis) = self.analysis.clone() else {
                    return (Task::none(), None);
                };
                let pending: Vec<&drukhal_core::merge::vanilla_fios::VanillaWinsFios> =
                    analysis.vanilla_fios.iter().filter(|item| !library.merged(&item.category, &item.key)).collect();
                if pending.is_empty() {
                    notice = Some((t!("All FIOS objects are already saved in the merged patch"), false));
                    return (Task::none(), notice);
                }
                let mut ready = Vec::new();
                let mut failed = Vec::new();
                for item in pending {
                    match prepare_vanilla_fios_fix(library, &analysis, item) {
                        Ok((script, prints)) => ready.push((item.category.clone(), item.key.clone(), script, prints)),
                        Err(e) => failed.push(e),
                    }
                }
                if ready.is_empty() {
                    notice = Some((failed[0].clone(), true));
                    return (Task::none(), notice);
                }
                if let Err(e) = library.backup_patch("before fixing vanilla FIOS") {
                    notice = Some((e, true));
                    return (Task::none(), notice);
                }
                self.patch_undo_available = true;
                let mut saved = 0usize;
                for (category, key, script, prints) in ready {
                    match library.save_merge(&category, &key, &script, prints) {
                        Ok(_) => saved += 1,
                        Err(e) => failed.push(e),
                    }
                }
                if !self.changed_ignored.is_empty() && saved > 0 {
                    self.rebuild(library);
                }
                notice = Some(if failed.is_empty() {
                    (
                        tnf!(
                            "Saved {count} FIOS object to the merged patch",
                            "Saved {count} FIOS objects to the merged patch",
                            count = saved
                        ),
                        false,
                    )
                } else {
                    (
                        tf!(
                            "Saved {saved} FIOS object(s) to the merged patch; {failed_count} failed ({first})",
                            saved = saved,
                            failed_count = failed.len(),
                            first = failed[0].as_str()
                        ),
                        saved == 0,
                    )
                });
                Task::none()
            }
            Message::CloseSheet => {
                self.patch_peek = None;
                self.smart_merge = None;
                self.flip_order = None;
                self.vanilla_fios_open = false;
                self.close_inline();
                self.script.close_sheet();
                self.ignore_rules.close_sheet();
                self.behind.close_sheet();
                Task::none()
            }
            Message::ToggleQueue => {
                self.queue_collapsed = !self.queue_collapsed;
                Task::none()
            }
            Message::SelectSourceTab(tab) => {
                self.source_tab = tab;
                if let SourceTab::Mod(n) = tab {
                    self.last_pane = Some(n);
                }
                Task::none()
            }
            Message::ScrollSourceTabs(delta) => {
                iced::widget::operation::scroll_by(source_tabs_id(), iced::widget::operation::AbsoluteOffset { x: delta, y: 0.0 })
            }
            Message::InlineHunkAction(n, shown_line) => {
                let line = self.version_line(n, shown_line);
                let hunk_idx = self
                    .pane_data_for(n)
                    .diff
                    .hunks
                    .iter()
                    .position(|h| h.right.contains(&line) || (h.right.is_empty() && h.right.start == line));
                if let Some(hunk) = hunk_idx {
                    let merge = self.merge_lines().join("\n");
                    if let Some(source) = self.versions.as_ref().and_then(|v| v.sources.get(n))
                        && let Some(taken) = take_change(&merge, &source.text, hunk, self.ignore_spacing)
                    {
                        self.set_merged(&taken, true);
                        return (Task::none(), None);
                    }
                }
                if let Some(block) = self.pane_data_for(n).block.get(line).copied().flatten() {
                    self.apply(Op::Replace, block);
                }
                Task::none()
            }
            Message::ToggleAiNotes => {
                self.ai_notes_expanded = !self.ai_notes_expanded;
                Task::none()
            }
            Message::VanillaAction(action) => {
                if !action.is_edit() {
                    self.vanilla_editor.perform(action);
                }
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
                        if saved == 0 {
                            t!("Skipped: the winning mods already match")
                        } else {
                            tnf!(
                                "Merged {count} simple conflict into the patch",
                                "Merged {count} simple conflicts into the patch",
                                count = saved
                            )
                        },
                        false,
                    ));
                }
                self.merging_simple = false;
                if saved > 0 && !self.changed_ignored.is_empty() {
                    self.rebuild(library);
                }
                Task::none()
            }
            Message::RemoveMerge(object, path) => {
                self.confirm_clear_patch = false;
                let id = match &object {
                    Some((c, k)) => PatchEntryId::Object(c.clone(), k.clone(), path.clone()),
                    None => PatchEntryId::File(path.clone()),
                };
                self.patch_selected.remove(&id);
                if self.patch_peek.as_ref() == Some(&id) {
                    self.patch_peek = None;
                }
                if self.patch_focus.as_ref() == Some(&id) {
                    self.patch_focus = None;
                }
                notice = Some(match library.remove_merge(object.as_ref(), &path) {
                    Ok(m) => {
                        self.patch_undo_available = true;
                        (m, false)
                    }
                    Err(e) => (e, true),
                });
                Task::none()
            }
            Message::AskClearPatch => {
                self.confirm_clear_patch = true;
                Task::none()
            }
            Message::CancelClearPatch => {
                self.confirm_clear_patch = false;
                Task::none()
            }
            Message::ConfirmClearPatch => {
                self.confirm_clear_patch = false;
                notice = Some(match library.remove_all_merges() {
                    Ok(m) => {
                        self.patch_undo_available = true;
                        self.patch_selected.clear();
                        self.patch_peek = None;
                        self.patch_focus = None;
                        (m, false)
                    }
                    Err(e) => (e, true),
                });
                Task::none()
            }
            Message::PatchSearch(s) => {
                self.patch_search = s;
                Task::none()
            }
            Message::PatchFilter(f) => {
                self.patch_filter = f;
                Task::none()
            }
            Message::PatchToggleSelect(id) => {
                if !self.patch_selected.remove(&id) {
                    self.patch_selected.insert(id);
                }
                Task::none()
            }
            Message::PatchClearSelection => {
                self.patch_selected.clear();
                Task::none()
            }
            Message::PatchRemoveSelected => {
                let entries: Vec<(Option<(String, String)>, String)> = self.patch_selected.iter().map(PatchEntryId::as_entry).collect();
                if !entries.is_empty() {
                    notice = Some(match library.remove_entries(&entries) {
                        Ok(m) => {
                            self.patch_undo_available = true;
                            self.patch_selected.clear();
                            self.patch_peek = None;
                            self.patch_focus = None;
                            (m, false)
                        }
                        Err(e) => (e, true),
                    });
                }
                Task::none()
            }
            Message::PatchKeepSelected => {
                notice = self.keep_selected_patch_merges(library);
                Task::none()
            }
            Message::PatchPeek(id) => {
                self.patch_peek = Some(id);
                Task::none()
            }
            Message::PatchClosePeek => {
                self.patch_peek = None;
                Task::none()
            }
            Message::PatchUndo => {
                notice = Some(match library.restore_latest_backup() {
                    Ok(m) => {
                        self.patch_undo_available = false;
                        self.patch_selected.clear();
                        self.patch_peek = None;
                        self.patch_focus = None;
                        (m, false)
                    }
                    Err(e) => (e, true),
                });
                Task::none()
            }
            Message::PatchToggleUpToDate => {
                self.patch_up_to_date_open = !self.patch_up_to_date_open;
                Task::none()
            }
            Message::PatchStep(delta) => {
                let ids = self.patch_visible_ids(library);
                if !ids.is_empty() {
                    let current = self.patch_focus.as_ref().and_then(|f| ids.iter().position(|id| id == f));
                    let next = match current {
                        Some(i) => (i as i32 + delta).clamp(0, ids.len() as i32 - 1) as usize,
                        None if delta < 0 => ids.len() - 1,
                        None => 0,
                    };
                    self.patch_focus = Some(ids[next].clone());
                }
                Task::none()
            }
            Message::PatchOpenFocused => {
                if let Some(id) = self.patch_focus.clone() {
                    return (Task::done(Message::OpenMerge(id.object(), id.path().to_owned())), notice);
                }
                Task::none()
            }
            Message::PatchRemoveFocused => {
                if let Some(id) = self.patch_focus.clone() {
                    return (Task::done(Message::RemoveMerge(id.object(), id.path().to_owned())), notice);
                }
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
                        Ok(m) => {
                            self.patch_undo_available = true;
                            (m, false)
                        }
                        Err(e) => (e, true),
                    });
                }
                Task::none()
            }
            Message::OpenMerge(object, path) => match self.analysis.clone() {
                None => {
                    notice = Some((
                        if self.scanning {
                            t!("Scanning conflicts… try again once the scan finishes")
                        } else {
                            t!("Scan the load order first")
                        },
                        false,
                    ));
                    Task::none()
                }
                Some(a) => {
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
            },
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
        let ignored = library.settings.ignored.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    scan::run_for_ignores(&mods, &enabled, revision, &languages, game_dir.as_deref(), version.as_deref(), &ignored)
                })
                .await
            },
            |result| match result {
                Ok((analysis, prints)) => Message::Scanned(Arc::new(analysis), Some(Arc::new(prints))),
                // A panicking scan is a bug; show an empty result rather than hang.
                Err(_) => Message::Scanned(
                    Arc::new(Analysis {
                        revision: 0,
                        names: Vec::new(),
                        ids: Vec::new(),
                        roots: Vec::new(),
                        report: Default::default(),
                        simple: Default::default(),
                        depends_on: Vec::new(),
                        vanilla_fios: Vec::new(),
                        seconds: 0.0,
                    }),
                    None,
                ),
            },
        )
    }

    /// Removes any key-ignored conflict or folder that the current ignore rules
    /// explicitly show again (`!pattern`), and saves settings if anything changed.
    fn reset_unignored_keys(&self, library: &mut Library) -> Result<(), String> {
        let Some(a) = &self.analysis else { return Ok(()) };
        let rules = Rules::parse(&library.settings.ignore_rules);
        let mut changed = false;
        for c in &a.report.objects {
            if matches!(rules.deciding_object(c, &a.names), Some((_, false))) {
                let key = scan::object_key(&c.category, &c.key);
                changed |= library.settings.ignored.remove(&key);
                changed |= library.settings.ignored_prints.remove(&key).is_some();
            }
        }
        for c in &a.report.files {
            if matches!(rules.deciding_file(c, &a.names), Some((_, false))) {
                let key = scan::file_key(&c.path);
                changed |= library.settings.ignored.remove(&key);
                changed |= library.settings.ignored_prints.remove(&key).is_some();
            }
        }
        let folder_keys: Vec<String> = library
            .settings
            .ignored
            .iter()
            .filter(|k| k.starts_with("objects-in:") || k.starts_with("files-in:"))
            .cloned()
            .collect();
        for key in folder_keys {
            let unignored = if let Some(category) = key.strip_prefix("objects-in:") {
                let mut in_folder = a.report.objects.iter().filter(|c| c.category == category).peekable();
                in_folder.peek().is_some() && in_folder.all(|c| matches!(rules.deciding_object(c, &a.names), Some((_, false))))
            } else if let Some(folder) = key.strip_prefix("files-in:") {
                let mut in_folder = a
                    .report
                    .files
                    .iter()
                    .filter(|c| scan::file_folder(&c.path).eq_ignore_ascii_case(folder))
                    .peekable();
                in_folder.peek().is_some() && in_folder.all(|c| matches!(rules.deciding_file(c, &a.names), Some((_, false))))
            } else {
                false
            };
            if unignored {
                changed |= library.settings.ignored.remove(&key);
            }
        }
        if changed {
            library.save_settings()?;
        }
        Ok(())
    }

    /// The conflicts the settings don't hide, again.
    fn rebuild(&mut self, library: &Library) {
        let Some(a) = &self.analysis else { return };
        let rules = Rules::parse(&library.settings.ignore_rules);
        let changed_by_key = scan::diff_ignored(a, &library.settings.ignored, &library.settings.ignored_prints, &self.scanned_ignored_prints);
        let changed_keys: BTreeSet<String> = changed_by_key.keys().cloned().collect();
        let ignores = Ignores {
            keys: &library.settings.ignored,
            changed: &changed_keys,
            rules: &rules,
            names: &a.names,
            dependencies: (!library.settings.show_dependency_conflicts).then_some(&a.depends_on[..]),
        };
        self.ignored = ignored_items(a, &ignores);
        self.changed_ignored = (0..a.report.objects.len())
            .filter_map(|i| {
                let item = Item::Object(i);
                if self.ignored.contains_key(&item) {
                    return None;
                }
                let c = &a.report.objects[i];
                let reasons = changed_by_key.get(&scan::object_key(&c.category, &c.key))?;
                Some((item, reasons.clone()))
            })
            .chain((0..a.report.files.len()).filter_map(|i| {
                let item = Item::File(i);
                if self.ignored.contains_key(&item) {
                    return None;
                }
                let f = &a.report.files[i];
                let reasons = changed_by_key.get(&scan::file_key(&f.path))?;
                Some((item, reasons.clone()))
            }))
            .collect();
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

    /// Current fingerprints for `item` from the last scan, or read from disk.
    fn prints_for_item(&self, a: &Analysis, item: Item) -> Vec<Print> {
        if let Some(key) = self.ignore_key(item)
            && let Some(prints) = self.scanned_ignored_prints.get(&key)
            && !prints.is_empty()
        {
            return prints.clone();
        }
        match item {
            Item::Object(i) => a.report.objects.get(i).map_or_else(Vec::new, |c| scan::object_conflict_prints(a, c)),
            Item::File(i) => a.report.files.get(i).map_or_else(Vec::new, |f| scan::file_conflict_prints(a, f)),
        }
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
        let changed = self.changed_ignored.contains_key(&item);
        match item {
            Item::Object(i) => {
                let c = &a.report.objects[i];
                let merged = library.merged(&c.category, &c.key);
                let stale = merged && is_stale(&library.stale, Some((&c.category, &c.key)), "");
                if merged {
                    standing(true, stale, a.simple.contains_key(&i), false)
                } else if changed {
                    Status::Changed
                } else {
                    standing(false, false, a.simple.contains_key(&i), false)
                }
            }
            Item::File(i) => {
                let path = &a.report.files[i].path;
                let merged = library.merged_file(path);
                if merged {
                    standing(true, is_stale(&library.stale, None, path), false, true)
                } else if changed {
                    Status::Changed
                } else {
                    standing(false, false, false, true)
                }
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
                    let changed = self.changed_ignored.contains_key(&item);
                    match item {
                        Item::Object(i) => {
                            let c = &a.report.objects[i];
                            let merged = library.merged(&c.category, &c.key);
                            if merged {
                                standing(true, objects.contains(&(c.category.as_str(), c.key.as_str())), a.simple.contains_key(&i), false)
                            } else if changed {
                                Status::Changed
                            } else {
                                standing(false, false, a.simple.contains_key(&i), false)
                            }
                        }
                        Item::File(i) => {
                            let path = &a.report.files[i].path;
                            let merged = library.merged_file(path);
                            if merged {
                                standing(true, files.contains(&path.to_ascii_lowercase()), false, true)
                            } else if changed {
                                Status::Changed
                            } else {
                                standing(false, false, false, true)
                            }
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
                    Filter::NeedsMerge => matches!(status, Status::NeedsMerge | Status::Stale | Status::Changed),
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
        self.vanilla_editor = code_editor::Content::new();
        self.ai_notes_expanded = false;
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
            let label = if s.replaces_stat_block { s.right.name.as_str() } else { s.left.name.as_str() };
            button(text(label).font(MONO).size(12))
                .padding([9, 16])
                .on_press(Message::InlineSelect(i))
                .style(move |_, st| filter_chip(p, i == at, st))
                .into()
        }))
        .spacing(6);
        let left_label = if comparison.replaces_stat_block {
            tf!("{label} · Raw stat block", label = comparison.left.source_label.as_str())
        } else {
            comparison.left.source_label.clone()
        };
        let left_code = crate::tool_ui::code_pane(p, left_label, comparison.left.path.clone(), &comparison.left.text, Fill);
        let left: Element<'a, Message> = if comparison.params.is_empty() {
            left_code
        } else {
            let param_lines: Vec<Element<'a, Message>> = comparison
                .params
                .iter()
                .map(|(k, v)| text(format!("{k} = {v}")).font(MONO).size(11.5).into())
                .collect();
            let params_box = container(
                column![
                    text(t!("Call parameters")).size(12).color(c(p.muted)),
                    scrollable(column(param_lines).spacing(2)).height(Length::Shrink),
                ]
                .spacing(6),
            )
            .padding([10, 14])
            .width(Fill)
            .max_height(130)
            .style(move |_| surface(p.container_low, p.on_window, 14.0));
            column![container(left_code).height(Fill), params_box].spacing(8).height(Fill).into()
        };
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
            .highlight_with::<ClausewitzHighlighter>(ClausewitzSettings::from_palette(p), clausewitz_highlight::format);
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
        let header: Element<'a, Message> = if comparison.replaces_stat_block {
            row![text(title).size(22), info_chip(t!("Replaces stat block"), p)]
                .spacing(10)
                .align_y(iced::Center)
                .into()
        } else {
            text(title).size(22).into()
        };
        let card = container(
            column![
                header,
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

    /// Focuses the search field of the queue or patch view, with its text selected.
    pub fn focus_search(&self) -> Task<Message> {
        let id = if self.view == View::Patches { patch_search_id() } else { search_id() };
        iced::widget::operation::focus(id.clone()).chain(iced::widget::operation::select_all(id))
    }

    fn patch_stale_index(library: &Library, id: &PatchEntryId) -> Option<usize> {
        let object = id.object();
        let path = id.path();
        library
            .stale
            .iter()
            .position(|s| s.object.as_ref() == object.as_ref() && (object.is_some() || s.path.eq_ignore_ascii_case(path)))
    }

    fn patch_rank(library: &Library, id: &PatchEntryId) -> u8 {
        match Self::patch_stale_index(library, id) {
            Some(at) if !library.stale[at].untracked => 0,
            Some(_) => 1,
            None => 2,
        }
    }

    fn patch_entry_matches(&self, library: &Library, id: &PatchEntryId, title: &str, category: &str, sources: &[String]) -> bool {
        let filter_ok = match &self.patch_filter {
            PatchFilter::All => true,
            PatchFilter::Outdated => Self::patch_rank(library, id) < 2,
            PatchFilter::UpToDate => Self::patch_rank(library, id) == 2,
            PatchFilter::Files => matches!(id, PatchEntryId::File(_)),
            PatchFilter::Mod(mod_name) => sources.iter().any(|s| s == mod_name),
        };
        if !filter_ok {
            return false;
        }
        let q = self.patch_search.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        title.to_ascii_lowercase().contains(&q) || category.to_ascii_lowercase().contains(&q) || sources.iter().any(|s| s.to_ascii_lowercase().contains(&q))
    }

    fn patch_visible_ids(&self, library: &Library) -> Vec<PatchEntryId> {
        let Some(patch) = &library.patch else {
            return Vec::new();
        };
        let mut items: Vec<(u8, PatchEntryId)> = Vec::new();
        for m in patch.merges() {
            let id = PatchEntryId::Object(m.category.clone(), m.key.clone(), m.file.clone());
            if self.patch_entry_matches(library, &id, &m.key, &m.category, &m.sources) {
                items.push((Self::patch_rank(library, &id), id));
            }
        }
        for f in patch.files() {
            let id = PatchEntryId::File(f.path.clone());
            if self.patch_entry_matches(library, &id, &f.path, "", &f.sources) {
                items.push((Self::patch_rank(library, &id), id));
            }
        }
        items.sort_by_key(|(rank, _)| *rank);
        items.into_iter().map(|(_, id)| id).collect()
    }

    fn keep_selected_patch_merges(&mut self, library: &mut Library) -> Notice {
        let stale: Vec<patch::Stale> = self
            .patch_selected
            .iter()
            .filter_map(|id| Self::patch_stale_index(library, id).and_then(|at| library.stale.get(at).cloned()))
            .collect();
        if stale.is_empty() {
            self.patch_selected.clear();
            return None;
        }
        let mut pairs = Vec::with_capacity(stale.len());
        for s in stale {
            match self.current_prints(library, &s) {
                Ok(p) => pairs.push((s, p)),
                Err(e) => return Some((e, true)),
            }
        }
        match library.keep_merges(&pairs) {
            Ok(count) => {
                self.patch_selected.clear();
                Some((tnf!("Kept {count} merge as it is", "Kept {count} merges as they are", count = count), false))
            }
            Err(e) => Some((e, true)),
        }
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
            if h.left.start < local.dst.end && h.left.end > local.dst.start {
                0
            } else if h.left.end <= local.dst.start {
                local.dst.start - h.left.end
            } else {
                h.left.start - local.dst.end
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
            if b.dst.start < h.left.end && b.dst.end > h.left.start {
                0
            } else if b.dst.end <= h.left.start {
                h.left.start - b.dst.end
            } else {
                b.dst.start - h.left.end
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
                            let c = &a.report.objects[i];
                            let has_replace = !a.report.replace_path_mods(&c.category).is_empty();
                            let resolved =
                                drukhal_core::merge::trivial::resolve_or_smart_merge(&c.category, &c.key, v.vanilla.as_ref(), &v.sources, has_replace)?;
                            let text = resolved.text;
                            if drukhal_core::merge::validate::redundant_winner_label(&c.category, &text, &v.sources).is_some() {
                                return None;
                            }
                            Some((c.category.clone(), c.key.clone(), text, v.prints))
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
                        t!("Just this conflict. Highlighted again if a mod updates it."),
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
                        t!("Just this file. Highlighted again if a mod updates it."),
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

    pub fn set_merge_all_busy(&mut self, busy: bool) {
        self.merge_all_busy = busy;
    }

    pub fn place_menu(&mut self, at: Point) {
        if let Some((_, place)) = &mut self.menu {
            *place = at;
        }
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

fn status_look(p: &Palette, s: Status) -> (String, Rgb) {
    match s {
        Status::NeedsMerge => (t!("Needs merge"), p.error),
        Status::Simple => (t!("Simple"), p.warning),
        Status::File => (t!("File"), p.accent),
        Status::Stale => (t!("Out of date"), p.warning),
        Status::Changed => (t!("Updated"), p.warning),
        Status::Done => (t!("Done"), p.success),
        Status::Ignored => (t!("Ignored"), p.muted),
    }
}

/// Every ignored conflict of the scan, and what hides it.
fn ignored_items(a: &Analysis, ignores: &Ignores) -> HashMap<Item, Why> {
    let why = |item_key: String, folder_key: String, rule: Option<usize>, dependencies: bool| {
        if ignores.keys.contains(&item_key) && !ignores.changed.contains(&item_key) {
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
        Status::Changed => tf!("{mods} · changed since ignored", mods = mods),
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
