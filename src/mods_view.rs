//! The Mods mode: what's installed, what's on and in what order,
//! collections, and launching the game. Nothing here mentions conflicts;
//! that's the Conflicts mode's job, so players who never merge never
//! meet them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use drukhal_core::load_order_state::State as LoadOrder;
use drukhal_core::mods::checks::Severity;
use drukhal_core::mods::filter::{self, Facts, Query};
use drukhal_core::mods::smart_sort::{self, Category, Placement, Profile, Run};
use drukhal_core::mods::{self, Source};
use drukhal_core::paradox::steam::ItemState;
use drukhal_core::paradox::{error_log, workshop};
use drukhal_core::settings::DisabledOrder;
use iced::widget::{button, column, container, mouse_area, opaque, pin, row, scrollable, space, stack, text, text_editor, text_input, toggler, tooltip};
use iced::{Color, Element, Fill, Length, Point, Shadow, Task, Vector, keyboard, mouse};

use crate::bulk_view;
use crate::collections_view;
use crate::housekeeping_view;
use crate::library::Library;
use crate::mod_details;
use crate::palette::Palette;
use crate::smart_sort_view;
use crate::style::{MONO, alpha, badge, c, centered, chip, filter_chip, ghost, icon, icons, info_chip, pill, search_field, surface, tile};
use crate::thumbnails;
use crate::whatif_view;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    LoadOrder,
    Collections,
    Housekeeping,
    Logs,
    Saves,
    ScriptProfile,
    Updates,
}

/// A mod being dragged in the load order, by load position.
#[derive(Debug, Clone, Copy)]
struct Drag {
    from: usize,
    /// The row under the cursor, and whether the drop goes below it.
    over: Option<(usize, bool)>,
}

/// Which toolbar sheet is open over the load order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SortMenu {
    Collection,
    Tools,
}

/// How tall a load order row is with its gap, to tell its top half from its bottom.
const ROW_HEIGHT: f32 = 56.0;

pub struct State {
    /// The selected mod, by index into the library's mods.
    selected: Option<usize>,
    /// The mods marked by Ctrl/Shift clicks, and the bulk action bar.
    bulk: bulk_view::State,
    /// The rows the current view, filter and search show, for range
    /// selection and Select All Shown.
    shown: Vec<usize>,
    view: View,
    search: String,
    /// The sidebar's filter, as in the GTK version.
    filter: filter::View,
    drag: Option<Drag>,
    /// What search and the filters know about each mod, by index.
    facts: Vec<Facts>,
    /// How many conflicts the last scan found for each mod, by index.
    conflict_counts: Vec<usize>,
    /// Each mod's Smart Sort section, by index, and the runs they make in
    /// the load order.
    categories: Vec<Option<Category>>,
    runs: Vec<Run>,
    /// Each enabled mod's folders, kept from the last plan.
    profiles: HashMap<PathBuf, Profile>,
    /// Which mods the files say load below another, from the last scan.
    below: HashMap<usize, usize>,
    /// The scan and load order the map was worked out from.
    below_key: Option<(u64, usize)>,
    /// The Smart Sort sheet, while open.
    sort: Option<smart_sort_view::Draft>,
    /// The sort choices sheet, while open.
    sort_menu: Option<SortMenu>,
    /// The name being typed for the selected mod, and its note.
    alias: String,
    note: text_editor::Content,
    /// Whether each mod changes files the game checksums, by content path.
    checksummed: HashMap<PathBuf, bool>,
    thumbnails: RefCell<thumbnails::Cache>,
    collections: collections_view::State,
    housekeeping: housekeeping_view::State,
    whatif: whatif_view::State,
    /// A mod's row menu, and where the right click happened.
    menu: Option<(usize, Point)>,
    /// The local mod the player asked to delete, by name, and what that removes.
    deleting: Option<(String, mods::remove::Plan)>,
    /// The name of the mod being deleted in the background.
    removing: Option<String>,
    /// What's typed in the row menu's load position field.
    position_input: Option<String>,
    /// Inline title editor state for a custom section separator: `(id, draft)`.
    editing_section: Option<(String, String)>,
    /// A requirement the player dismissed from the details pane, by Workshop
    /// id and name, until they move on to another mod.
    dismissed: Option<(u64, String)>,
    /// The errors the game's last log credits to each mod, by id, as of
    /// the last read.
    game_errors: Option<GameErrors>,
    /// The read of the log under way, if one is.
    errors_wanted: Option<ErrorsKey>,
}

/// What the credited errors were worked out from: the log as written, and
/// the load order (which decides which mod's copy of a file loads).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorsKey {
    written: Option<std::time::SystemTime>,
    revision: u64,
}

struct GameErrors {
    key: ErrorsKey,
    by_mod: HashMap<String, usize>,
}

/// Credits the log's errors to mods; `log` is read here, so not on the UI thread.
fn credit_errors(log: &std::path::Path, mods: &[error_log::LogMod]) -> HashMap<String, usize> {
    let src = std::fs::read(log).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    error_log::analyze(&src, mods)
        .groups
        .iter()
        .filter_map(|g| Some((g.mod_id.clone()?, g.total())))
        .collect()
}

/// The mod search field, so Ctrl+F can focus it.
pub const SEARCH_INPUT: &str = "mod-search";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Up,
    Down,
    Top,
    Bottom,
}

#[derive(Debug, Clone)]
pub enum Message {
    View(View),
    /// A click on a load order row, or an action in the bulk bar.
    Bulk(bulk_view::Message),
    Toggle(usize, bool),
    /// Move the mod at a load position by some places.
    MoveBy(usize, isize),
    Search(String),
    /// Show one of the sidebar's filters.
    Filter(filter::View),
    /// Open the Smart Sort sheet.
    OpenSort,
    /// Open the sheet of sort choices for the load order or disabled mods.
    OpenSortMenu(SortMenu),
    CloseSortMenu,
    /// Sort by name, keeping dependencies in order.
    SortAlphabetical,
    /// Move each mod after the mods it depends on.
    SortDependencies,
    /// Order the mods not in the load order, and save that choice.
    DisabledOrder(DisabledOrder),
    /// Close it without touching the load order.
    SortClose,
    /// Take the order the Smart Sort sheet previews.
    SortApply,
    /// A section choice in the Smart Sort sheet.
    Sort(smart_sort_view::Message),
    /// The details pane's name and note editors and its quick actions.
    Details(mod_details::Message),
    /// Pressed on a row's handle, by load position.
    DragStart(usize),
    /// The cursor moved over a row while dragging, `y` from its top.
    DragOver(usize, f32),
    /// The mouse button came up anywhere; the app sends this.
    DragEnd,
    /// Keyboard reorder of the selected mod(s) (`Alt+Up`/`Down`/`Home`/`End`).
    MoveSelected(Move),
    Save,
    Undo,
    Redo,
    Launch {
        resume: bool,
    },
    SwitchCollection(String),
    NewCollection,
    /// Open the Workshop search for compatibility patches.
    FindPatches,
    /// Enable every mod, or disable them all when they're all on.
    ToggleAll,
    /// The errors credited to each mod, read in the background for this key.
    GameErrorsRead(ErrorsKey, HashMap<String, usize>),
    /// Open the list of enabled mods the game's version isn't covered by;
    /// the app routes this.
    OutdatedMods,
    OpenFolder(usize),
    OpenWorkshop(u64),
    /// From the row menu: open the Workshop item in Steam.
    OpenInSteam(u64),
    CopyWorkshopLink(u64),
    /// From the row menu: open the Workshop page, and say to unsubscribe there.
    UnsubscribeInSteam(usize),
    /// From the row menu: enable the required mods that are installed and
    /// open the Workshop pages of those that aren't.
    GetRequirements(usize),
    /// From the row menu: select the mod; the app routes this to the Conflicts page.
    ShowConflicts(usize),
    /// The row menu's load position field was edited.
    PositionInput(String),
    /// The row menu's load position field was submitted for this position.
    MoveToTyped(usize),
    Collections(collections_view::Message),
    Housekeeping(housekeeping_view::Message),
    WhatIf(whatif_view::Message),
    /// Escape, to close an open sheet before it cancels a drag.
    Escape,
    /// Open a mod row's menu at the cursor.
    OpenMenu(usize),
    CloseMenu,
    /// Ask to delete a local mod; the confirm sheet says what goes.
    AskDelete(usize),
    ConfirmDelete,
    CancelDelete,
    /// A local mod's files were moved to the backups folder, off the UI thread.
    Deleted(String, Result<mods::remove::Removed, String>),
    /// From the row menu: show one mod in the details pane.
    ShowDetails(usize),
    /// From the row menu: focus that mod's alias or note field.
    EditAlias(usize),
    EditNote(usize),
    /// MO2-style collapsible custom section separators (saved only to `collections.json`).
    AddSection(Option<String>),
    ToggleSection(String),
    CycleSectionColor(String),
    RemoveSection(String),
    StartEditSection(String, String),
    SectionTitleEdited(String),
    CommitSectionTitle,
    CancelSectionEdit,
    /// Clear active search query and filter chip.
    ClearFilters,
    /// Step selection up/down through shown mods via keyboard.
    SelectStep(isize),
    /// Toggle the currently selected mod enabled/disabled via keyboard.
    ToggleSelected,
    /// Open Preferences from empty state (routed by app).
    OpenPreferences,
    /// Reload mods from empty state (routed by app).
    ReloadMods,
    /// Mark or unmark an outdated mod as fine for the current game version.
    MarkFine(usize, bool),
    /// Workshop previews finished downloading; ids Steam actually saved.
    PreviewsReady(Vec<u64>),
    /// Zipped mods were unpacked in the background; how many were.
    ZipsUnpacked(usize),
}

/// What happened, for the app's status line: a message, and whether it's
/// an error.
pub type Notice = Option<(String, bool)>;

impl State {
    pub fn new(library: &Library) -> Self {
        let mut state = Self {
            selected: library.state.enabled.first().copied().or((!library.state.mods.is_empty()).then_some(0)),
            bulk: bulk_view::State::new(),
            shown: Vec::new(),
            view: View::LoadOrder,
            search: String::new(),
            filter: filter::View::All,
            drag: None,
            facts: Vec::new(),
            conflict_counts: Vec::new(),
            position_input: None,
            editing_section: None,
            categories: Vec::new(),
            runs: Vec::new(),
            profiles: HashMap::new(),
            below: HashMap::new(),
            below_key: None,
            sort: None,
            sort_menu: None,
            alias: String::new(),
            note: text_editor::Content::new(),
            checksummed: HashMap::new(),
            thumbnails: RefCell::default(),
            collections: collections_view::State::new(),
            housekeeping: housekeeping_view::State::new(library),
            whatif: whatif_view::State::new(),
            menu: None,
            deleting: None,
            removing: None,
            dismissed: None,
            game_errors: None,
            errors_wanted: None,
        };
        state.sync_details(library);
        state.refresh(library);
        state
    }

    /// The app saw a key go down or up: remember Ctrl and Shift for the
    /// next row click.
    pub fn modifiers(&mut self, modifiers: keyboard::Modifiers) {
        self.bulk.set_modifiers(modifiers);
    }

    /// Asks Steam for the previews of Workshop mods that have no picture of
    /// their own. The task is quiet: a preview Steam doesn't have is just a
    /// placeholder.
    pub fn prefetch_previews(&self, library: &Library) -> Task<Message> {
        let ids = self.thumbnails.borrow_mut().missing_previews(&library.state.mods);
        if ids.is_empty() {
            return Task::none();
        }
        Task::perform(thumbnails::download(ids), Message::PreviewsReady)
    }

    /// Applies the settings that the mod list shows, after the preferences
    /// changed without reloading the mods.
    pub fn settings_changed(&mut self, library: &Library) {
        self.sync_details(library);
        self.refresh(library);
    }

    /// Reads the selected mod's name and note into the editors.
    /// Saves any unsaved alias or note edits for the currently selected mod
    /// before switching focus, so edits are never silently discarded.
    fn flush_details(&mut self, library: &mut Library) {
        let Some(i) = self.selected.filter(|&i| i < library.state.mods.len()) else {
            return;
        };
        let m = library.mod_at(i);
        let (id, real) = (m.id.clone(), mods::display_name(m).trim().to_owned());
        let saved_alias = library.settings.aliases.get(&id).map_or("", String::as_str).to_owned();
        let draft_alias = self.alias.trim().to_owned();
        let saved_note = library.settings.notes.get(&id).map_or("", String::as_str).to_owned();
        let draft_note = self.note.text().trim().to_owned();
        let mut changed = false;
        if draft_alias != saved_alias {
            if draft_alias.is_empty() || draft_alias == real {
                library.settings.aliases.remove(&id);
            } else {
                library.settings.aliases.insert(id.clone(), draft_alias);
            }
            changed = true;
        }
        if draft_note != saved_note {
            if draft_note.is_empty() {
                library.settings.notes.remove(&id);
            } else {
                library.settings.notes.insert(id, draft_note);
            }
            changed = true;
        }
        if changed {
            let _ = library.save_settings();
        }
    }

    fn sync_details(&mut self, library: &Library) {
        self.dismissed = None;
        let Some(i) = self.selected.filter(|&i| i < library.state.mods.len()) else {
            self.alias.clear();
            self.note = text_editor::Content::new();
            return;
        };
        let m = library.mod_at(i);
        self.alias = library.settings.aliases.get(&m.id).cloned().unwrap_or_default();
        self.note = text_editor::Content::with_text(library.settings.notes.get(&m.id).map(String::as_str).unwrap_or(""));
    }

    /// Works out the facts search and filters use, and the Smart Sort plan
    /// the category headers show. Reading mod folders is cached.
    fn refresh(&mut self, library: &Library) {
        let state = &library.state;
        self.facts = vec![
            Facts {
                text: String::new(),
                enabled: false,
                achievements: true,
                source: Source::Local,
                version: String::new(),
                conflicts: false,
                outdated: false,
                attention: false,
                category: None
            };
            state.mods.len()
        ];
        // What the last scan says about each mod, only while it still
        // describes this load order.
        let mut counts = vec![0usize; state.mods.len()];
        if let Some(analysis) = library.analysis.as_ref().filter(|a| a.revision == state.revision) {
            let per_mod = analysis.report.counts_by_mod_where(analysis.ids.len(), |_| true, |_| true);
            let by_id: HashMap<&str, usize> = state.mods.iter().enumerate().map(|(i, m)| (m.id.as_str(), i)).collect();
            for (position, &n) in per_mod.iter().enumerate() {
                if let Some(&i) = analysis.ids.get(position).and_then(|id| by_id.get(id.as_str())) {
                    counts[i] = n;
                }
            }
        }
        self.conflict_counts = counts.clone();
        let game = library.game_version();
        // Reading every mod's files to answer this is only worth it when
        // something asks.
        let care_achievements = self.filter == filter::View::NoAchievements || self.search.to_lowercase().contains("achievement");
        for (i, m) in state.mods.iter().enumerate() {
            let enabled = state.enabled.contains(&i);
            let version = m.descriptor.game_version().to_owned();
            let marked_fine = game.is_some_and(|game| library.settings.is_fine_for(&m.id, game));
            let outdated = !marked_fine && game.is_some_and(|game| !version.is_empty() && !drukhal_core::mods::checks::version_matches(&version, game));
            let issues = library.issues.get(&i).map(Vec::as_slice).unwrap_or_default();
            let attention = m.error.is_some() || issues.iter().any(|issue| issue.severity == Severity::Warning);
            let mut text = vec![
                name(library, i).to_owned(),
                mods::display_name(m).to_owned(),
                source_label(m.source),
                m.descriptor.tags.join(" "),
            ];
            if let Some(id) = m.descriptor.remote_file_id {
                text.push(id.to_string());
            }
            if let Some(note) = library.settings.notes.get(&m.id) {
                text.push(note.clone());
            }
            self.facts[i] = Facts {
                text: text.join(" ").to_lowercase(),
                enabled,
                achievements: !enabled || !(care_achievements || self.selected == Some(i)) || !self.changes_checksum(m),
                source: m.source,
                version,
                conflicts: counts[i] > 0,
                outdated,
                attention,
                category: None,
            };
        }
        self.plan(library);
        // The rows the lists actually show, after search and filters.
        // Shift+click takes a range of these, and Select All Shown picks
        // exactly them; a mod hidden by a filter is still marked if it was
        // marked before.
        let query = Query::parse(&self.search);
        let matches = |i: usize| self.facts.get(i).is_some_and(|facts| query.matches(facts) && self.filter.matches(facts));
        self.shown = library
            .state
            .enabled
            .iter()
            .copied()
            .filter(|&i| matches(i))
            .chain(
                library
                    .state
                    .disabled_in(library.settings.disabled_order, &library.settings.aliases)
                    .into_iter()
                    .filter(|&i| matches(i)),
            )
            .collect();
        self.bulk.retain_valid(state.mods.len());
    }

    /// Where Smart Sort would put each enabled mod, for the headers and the
    /// sheet. Reads the folders of mods it hasn't seen yet.
    fn plan(&mut self, library: &Library) {
        let state = &library.state;
        self.categories = vec![None; state.mods.len()];
        self.runs.clear();
        for &i in &state.enabled {
            let Some(content) = &state.mods[i].content else { continue };
            if !self.profiles.contains_key(content)
                && let Some(files) = mods::archive::cached(content)
            {
                self.profiles.insert(content.clone(), Profile::read(&files));
            }
        }
        let profiles: HashMap<usize, Profile> = state
            .enabled
            .iter()
            .filter_map(|&i| Some((i, self.profiles.get(state.mods[i].content.as_ref()?).cloned()?)))
            .collect();
        let key = (state.revision, library.analysis.as_ref().map_or(0, |a| std::sync::Arc::as_ptr(a) as usize));
        if self.below_key != Some(key) {
            self.below = below_map(library, state);
            self.below_key = Some(key);
        }
        let overrides = library
            .settings
            .sort_categories
            .iter()
            .filter_map(|(id, key)| Some((id.clone(), Category::from_key(key)?)))
            .collect();
        let by_hand = smart_sort_view::by_hand_indexes(&state.mods, &library.settings.placed_below);
        let placed: Vec<Placement> = smart_sort::plan(
            &state.mods,
            &state.enabled,
            &profiles,
            &overrides,
            &drukhal_core::merge::patch::is_patch,
            &self.below,
            &by_hand,
        );
        for placement in &placed {
            self.categories[placement.index] = Some(placement.category);
            if let Some(facts) = self.facts.get_mut(placement.index) {
                facts.category = Some(placement.category);
            }
        }
        self.runs = smart_sort::runs(&state.enabled, &placed);
    }

    /// Whether the mod changes files the game checksums, remembered until
    /// the mods' files may have changed.
    fn changes_checksum(&mut self, m: &mods::Mod) -> bool {
        let Some(content) = &m.content else { return false };
        if let Some(&known) = self.checksummed.get(content) {
            return known;
        }
        // Not unpacked yet: answer no, and ask again next time.
        let Some(root) = mods::archive::cached(content) else { return false };
        let changes = drukhal_core::multiplayer::changes_checksum(&root);
        self.checksummed.insert(content.clone(), changes);
        changes
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Notice) {
        let done = |r: Result<String, String>| match r {
            Ok(s) if s.is_empty() => None,
            Ok(s) => Some((s, false)),
            Err(e) => Some((e, true)),
        };
        let mut task = Task::none();
        let notice = match message {
            Message::PreviewsReady(ids) => {
                self.thumbnails.borrow_mut().previews_ready(&ids);
                None
            }
            Message::ZipsUnpacked(unpacked) => {
                if unpacked == 0 {
                    return (Task::none(), None);
                }
                drukhal_core::diagnostics::log!("mods", "Unpacked {unpacked} zipped mods");
                // What was read from the zips' absence is wrong now:
                // thumbnails, Smart Sort folders, checksummed files.
                *self.thumbnails.borrow_mut() = Default::default();
                self.profiles.clear();
                self.checksummed.clear();
                self.refresh(library);
                library.check_stale();
                None
            }
            Message::View(v) => {
                self.view = v;
                if v == View::Collections {
                    task = self.collections.refresh_frozen(library).map(Message::Collections);
                }
                None
            }
            Message::GameErrorsRead(key, by_mod) => {
                if self.errors_wanted == Some(key) {
                    self.errors_wanted = None;
                    self.game_errors = Some(GameErrors { key, by_mod });
                }
                None
            }
            Message::Bulk(m) => {
                self.sort_menu = None;
                let effect = self.bulk.update(library, m, &self.shown);
                if let Some(i) = effect.focus {
                    self.flush_details(library);
                    self.selected = Some(i);
                    self.sync_details(library);
                }
                effect.notice
            }
            Message::Toggle(i, on) => {
                self.flush_details(library);
                library.state.set_enabled(i, on);
                self.selected = Some(i);
                self.sync_details(library);
                None
            }
            Message::ClearFilters => {
                self.search.clear();
                self.filter = filter::View::All;
                None
            }
            Message::SelectStep(delta) => {
                if self.shown.is_empty() {
                    return (Task::none(), None);
                }
                let next_pos = match self.selected.and_then(|s| self.shown.iter().position(|&i| i == s)) {
                    Some(pos) => (pos as isize + delta).clamp(0, self.shown.len() as isize - 1) as usize,
                    None => 0,
                };
                let next_mod = self.shown[next_pos];
                if self.selected != Some(next_mod) {
                    self.flush_details(library);
                    self.selected = Some(next_mod);
                    self.bulk.clear();
                    self.sync_details(library);
                }
                None
            }
            Message::ToggleSelected => {
                let Some(i) = self.selected.filter(|&i| i < library.state.mods.len()) else {
                    return (Task::none(), None);
                };
                let on = !library.state.enabled.contains(&i);
                library.state.set_enabled(i, on);
                None
            }
            Message::OpenPreferences | Message::ReloadMods => None,
            Message::MarkFine(i, fine) => self.mark_fine(library, i, fine),
            Message::MoveBy(pos, by) => {
                let to = pos as isize + by;
                if to >= 0
                    && let Some(&idx) = library.state.enabled.get(pos)
                {
                    let before = library.state.enabled.clone();
                    library.state.move_to(pos, to as usize);
                    if library.state.enabled != before {
                        library.record_manual_placements(&[idx])
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Message::Search(s) => {
                self.search = s;
                None
            }
            Message::Filter(view) => {
                self.filter = view;
                None
            }
            Message::OpenSortMenu(which) => {
                self.sort_menu = Some(which);
                None
            }
            Message::CloseSortMenu => {
                self.sort_menu = None;
                None
            }
            Message::OpenSort => {
                self.sort_menu = None;
                if library.state.enabled.is_empty() {
                    return (Task::none(), Some((t!("No mods are enabled"), true)));
                }
                for &i in &library.state.enabled {
                    let Some(content) = &library.state.mods[i].content else { continue };
                    if !self.profiles.contains_key(content)
                        && let Some(files) = mods::archive::cached(content)
                    {
                        self.profiles.insert(content.clone(), Profile::read(&files));
                    }
                }
                let profiles: HashMap<usize, Profile> = library
                    .state
                    .enabled
                    .iter()
                    .filter_map(|&i| Some((i, self.profiles.get(library.state.mods[i].content.as_ref()?).cloned()?)))
                    .collect();
                self.below = below_map(library, &library.state);
                self.sort = Some(smart_sort_view::Draft::new(&library.state, profiles, self.below.clone(), &library.settings));
                self.view = View::LoadOrder;
                None
            }
            Message::SortAlphabetical => {
                self.sort_menu = None;
                if library.state.sort_alphabetically() {
                    Some((t!("Sorted mods alphabetically, after their dependencies"), false))
                } else {
                    Some((t!("Already in alphabetical order"), false))
                }
            }
            Message::SortDependencies => {
                self.sort_menu = None;
                let plan = library.state.sort_by_dependencies_minimal();
                let notice = if !plan.cycles.is_empty() {
                    let cycles = plan.cycles.len();
                    if plan.moves.is_empty() {
                        tnf!(
                            "Already in order; {count} dependency cycle cannot be sorted",
                            "Already in order; {count} dependency cycles cannot be sorted",
                            count = cycles
                        )
                    } else {
                        tnf!(
                            "Moved {count} mod after its dependencies ({cycles} cycle left as-is)",
                            "Moved {count} mods after their dependencies ({cycles} cycles left as-is)",
                            count = plan.moves.len(),
                            cycles = cycles
                        )
                    }
                } else if !plan.moves.is_empty() {
                    tnf!(
                        "Moved {count} mod after its dependencies",
                        "Moved {count} mods after their dependencies",
                        count = plan.moves.len()
                    )
                } else {
                    t!("Already in dependency order")
                };
                Some((notice, false))
            }
            Message::DisabledOrder(order) => {
                self.sort_menu = None;
                if library.settings.disabled_order == order {
                    return (Task::none(), Some((t!("The disabled list is already in that order"), false)));
                }
                library.settings.disabled_order = order;
                let notice = done(library.save_settings().map(|()| match order {
                    DisabledOrder::Name => t!("Sorted disabled mods by name"),
                    DisabledOrder::RecentlyUpdated => t!("Sorted disabled mods by last Workshop update"),
                }));
                // The shown order feeds Select All Shown and range selection.
                self.refresh(library);
                return (Task::none(), notice);
            }
            Message::SortClose => {
                self.sort = None;
                None
            }
            Message::SortApply => {
                let Some(draft) = self.sort.take() else {
                    return (Task::none(), None);
                };
                library.settings.sort_categories = draft.overrides().iter().map(|(id, category)| (id.clone(), category.key().to_owned())).collect();
                library.settings.placed_below = draft.placed_by_hand().clone();
                let saved = library.save_settings().map(|()| t!("Sorted the load order into sections"));
                if saved.is_ok() && library.state.reorder(draft.order()) {
                    library.recheck();
                }
                Some(match saved {
                    Ok(message) => (message, false),
                    Err(error) => (error, true),
                })
            }
            Message::Sort(m) => {
                if let Some(draft) = &mut self.sort {
                    draft.apply(&library.state.mods, m);
                }
                None
            }
            Message::Details(m) => self.details(library, m),
            Message::DragStart(pos) => {
                if let Some(i) = library.state.enabled.get(pos).copied() {
                    self.selected = Some(i);
                    if !self.bulk.contains(i) {
                        self.bulk.clear();
                    }
                }
                self.drag = Some(Drag { from: pos, over: None });
                None
            }
            Message::DragOver(pos, y) => {
                if let Some(drag) = &mut self.drag {
                    drag.over = Some((pos, y > ROW_HEIGHT / 2.0));
                }
                None
            }
            Message::DragEnd => {
                if let Some(Drag {
                    from,
                    over: Some((target, below)),
                }) = self.drag.take()
                {
                    let drop_before = if below { target + 1 } else { target };
                    let group = self.drag_group(library, from);
                    if group.len() > 1 {
                        let before = library.state.enabled.clone();
                        if library.state.move_group(&group, drop_before) && library.state.enabled != before {
                            library.record_manual_placements(&group)
                        } else {
                            None
                        }
                    } else if let Some(&idx) = library.state.enabled.get(from) {
                        let before = library.state.enabled.clone();
                        library.state.move_enabled(from, drop_before);
                        if library.state.enabled != before {
                            library.record_manual_placements(&[idx])
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Message::MoveSelected(dir) => self.move_selected(library, dir),
            Message::Save => done(library.save()),
            Message::Undo => {
                library.state.undo();
                None
            }
            Message::Redo => {
                library.state.redo();
                None
            }
            Message::Launch { resume } => done(library.launch(resume)),
            Message::SwitchCollection(name) => done(library.switch_collection(&name)),
            Message::NewCollection => done(library.new_collection()),
            Message::FindPatches | Message::OutdatedMods => {
                self.sort_menu = None;
                None
            }
            Message::ToggleAll => {
                self.sort_menu = None;
                toggle_all(&mut library.state).map(|done| (done, false))
            }
            Message::OpenFolder(i) => {
                let folder = library.mod_at(i).content.clone();
                match folder {
                    Some(dir) => done(
                        drukhal_core::platform::open(&dir.to_string_lossy())
                            .map(|_| String::new())
                            .map_err(|e| tf!("Could not open the folder: {error}", error = e)),
                    ),
                    None => Some((t!("This mod's files weren't found"), true)),
                }
            }
            Message::OpenWorkshop(id) => done(
                drukhal_core::platform::open(&workshop::page_url(id))
                    .map(|_| String::new())
                    .map_err(|e| tf!("Could not open the Workshop page: {error}", error = e)),
            ),
            Message::OpenInSteam(id) => {
                self.menu = None;
                done(open_in_steam(id).map(|()| String::new()))
            }
            Message::CopyWorkshopLink(id) => {
                self.menu = None;
                task = iced::clipboard::write(workshop::page_url(id));
                Some((t!("Copied the Workshop link"), false))
            }
            Message::UnsubscribeInSteam(i) => {
                self.menu = None;
                let m = library.mod_at(i);
                match (m.descriptor.remote_file_id, name(library, i).to_owned()) {
                    (Some(id), name) => match open_in_steam(id) {
                        Ok(()) => Some((
                            tf!("Click Unsubscribe on {name}'s page in Steam, then reload the mods (F5)", name = name),
                            false,
                        )),
                        Err(e) => Some((e, true)),
                    },
                    (None, _) => None,
                }
            }
            Message::GetRequirements(i) => {
                self.menu = None;
                let (to_enable, missing) = requirements_to_get(&library.state.mods, &library.state.enabled, i);
                let mut parts: Vec<String> = Vec::new();
                let mut is_error = false;
                if !to_enable.is_empty() {
                    let mut order = library.state.enabled.clone();
                    order.extend(&to_enable);
                    let sorted = mods::checks::sort_by_dependencies(&library.state.mods, &order);
                    library.state.reorder(sorted);
                    parts.push(tnf!(
                        "Enabled {count} mod this mod requires",
                        "Enabled {count} mods this mod requires",
                        count = to_enable.len()
                    ));
                }
                if !missing.is_empty() {
                    let errors: Vec<String> = missing.iter().filter_map(|&id| open_in_steam(id).err()).collect();
                    let opened = missing.len() - errors.len();
                    if opened > 0 {
                        parts.push(tnf!(
                            "Opened {count} Workshop page in Steam: subscribe there, then reload (F5)",
                            "Opened {count} Workshop pages in Steam: subscribe there, then reload (F5)",
                            count = opened
                        ));
                    }
                    if let Some(first) = errors.first() {
                        is_error = true;
                        parts.push(first.clone());
                    }
                }
                (!parts.is_empty()).then(|| (parts.join("; "), is_error))
            }
            Message::ShowConflicts(i) => {
                self.menu = None;
                self.selected = Some(i);
                self.sync_details(library);
                None
            }
            Message::PositionInput(text) => {
                self.position_input = Some(text);
                None
            }
            Message::MoveToTyped(pos) => {
                self.menu = None;
                if let Some(to) = self.position_input.take().and_then(|typed| typed_position(&typed, library.state.enabled.len()))
                    && let Some(&idx) = library.state.enabled.get(pos)
                {
                    let before = library.state.enabled.clone();
                    library.state.move_to(pos, to);
                    if library.state.enabled != before {
                        library.record_manual_placements(&[idx])
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Message::Collections(m) => {
                let (more, notice) = self.collections.update(library, m);
                task = more.map(Message::Collections);
                notice
            }
            Message::Housekeeping(m) => {
                let (more, notice) = self.housekeeping.update(library, m);
                task = more.map(Message::Housekeeping);
                notice
            }
            Message::OpenMenu(i) => {
                self.menu = Some((i, Point::ORIGIN));
                self.position_input = None;
                None
            }
            Message::CloseMenu => {
                self.menu = None;
                None
            }
            Message::AskDelete(i) => {
                self.menu = None;
                if self.removing.is_some() {
                    return (Task::none(), None);
                }
                match library.state.mods.get(i).map(|m| mods::remove::plan(&library.user_dir, m, &library.state.mods)) {
                    Some(Ok(plan)) => {
                        self.deleting = Some((name(library, i).to_owned(), plan));
                        None
                    }
                    Some(Err(e)) => Some((e.to_string(), true)),
                    None => None,
                }
            }
            Message::CancelDelete => {
                self.deleting = None;
                None
            }
            Message::ConfirmDelete => {
                if let Some((name, plan)) = self.deleting.take() {
                    let (user_dir, backup_dir, all) = (library.user_dir.clone(), library.backup_dir.clone(), library.state.mods.clone());
                    self.removing = Some(name.clone());
                    task = Task::perform(
                        async move {
                            tokio::task::spawn_blocking(move || mods::remove::remove(&user_dir, &backup_dir, &plan, &all))
                                .await
                                .unwrap_or_else(|e| Err(e.to_string()))
                        },
                        move |result| Message::Deleted(name.clone(), result),
                    );
                }
                None
            }
            Message::Deleted(name, result) => {
                self.removing = None;
                if result.is_ok() {
                    self.bulk.clear();
                }
                let reloaded = result.is_ok();
                let notice = done(library.deleted(&name, result));
                if reloaded {
                    self.selected = library.state.enabled.first().copied().or((!library.state.mods.is_empty()).then_some(0));
                    self.sync_details(library);
                }
                notice
            }
            Message::ShowDetails(i) => {
                self.menu = None;
                self.selected = Some(i);
                self.sync_details(library);
                None
            }
            Message::EditAlias(i) => {
                self.menu = None;
                self.selected = Some(i);
                self.sync_details(library);
                task = iced::widget::operation::focus(mod_details::ALIAS_INPUT);
                None
            }
            Message::EditNote(i) => {
                self.menu = None;
                self.selected = Some(i);
                self.sync_details(library);
                task = iced::widget::operation::focus(mod_details::NOTE_INPUT);
                None
            }
            Message::WhatIf(m) => {
                self.sort_menu = None;
                let (t, n) = self.whatif.update(library, m);
                task = t.map(Message::WhatIf);
                if self.whatif.take_applied() {
                    self.refresh(library);
                }
                n
            }
            Message::AddSection(before_mod) => {
                self.menu = None;
                let active = library.collections.active.clone();
                if let Some(col) = library.collections.get_mut(&active) {
                    let id = col.add_separator(&t!("New Section"), before_mod, drukhal_core::mods::collections::SeparatorColor::Slate);
                    self.editing_section = Some((id, t!("New Section")));
                }
                library.save_collections().err().map(|e| (e, true))
            }
            Message::ToggleSection(id) => {
                let active = library.collections.active.clone();
                if let Some(col) = library.collections.get_mut(&active) {
                    col.toggle_separator_collapsed(&id);
                }
                library.save_collections().err().map(|e| (e, true))
            }
            Message::CycleSectionColor(id) => {
                let active = library.collections.active.clone();
                if let Some(col) = library.collections.get_mut(&active) {
                    col.cycle_separator_color(&id);
                }
                library.save_collections().err().map(|e| (e, true))
            }
            Message::RemoveSection(id) => {
                let active = library.collections.active.clone();
                if let Some(col) = library.collections.get_mut(&active) {
                    col.remove_separator(&id);
                }
                if self.editing_section.as_ref().is_some_and(|(eid, _)| eid == &id) {
                    self.editing_section = None;
                }
                library.save_collections().err().map(|e| (e, true))
            }
            Message::StartEditSection(id, title) => {
                self.editing_section = Some((id, title));
                None
            }
            Message::SectionTitleEdited(title) => {
                if let Some((_, draft)) = &mut self.editing_section {
                    *draft = title;
                }
                None
            }
            Message::CommitSectionTitle => {
                if let Some((id, draft)) = self.editing_section.take() {
                    let active = library.collections.active.clone();
                    if let Some(col) = library.collections.get_mut(&active) {
                        col.rename_separator(&id, &draft);
                    }
                    library.save_collections().err().map(|e| (e, true))
                } else {
                    None
                }
            }
            Message::CancelSectionEdit => {
                self.editing_section = None;
                None
            }
            Message::Escape => {
                // A sheet takes Escape first, then the row menu, then the
                // bar's menu, then clearing a multi-selection and a drag.
                if self.editing_section.take().is_some() {
                    return (Task::none(), None);
                }
                if self.whatif.is_open() {
                    let _ = self.whatif.update(library, whatif_view::Message::Close);
                    return (Task::none(), None);
                }
                if self.deleting.take().is_some() || self.sort_menu.take().is_some() || self.menu.take().is_some() {
                    return (Task::none(), None);
                }
                if !self.collections.escape() && !self.housekeeping.escape() {
                    if self.bulk.menu_open() {
                        self.bulk.close_menu();
                    } else if self.bulk.selected().len() > 1 {
                        self.bulk.clear();
                    } else {
                        self.drag = None;
                    }
                }
                None
            }
        };
        library.recheck();
        self.refresh(library);
        (task, notice)
    }

    /// The open sheet of the view that has one, drawn over the whole window.
    pub fn overlay<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
        self.delete_overlay(p)
            .or_else(|| self.whatif.overlay(library, p).map(|sheet| sheet.map(Message::WhatIf)))
            .or_else(|| self.sort_menu_overlay(library, p))
            .or_else(|| self.row_menu(library, p))
            .or_else(|| self.sort_overlay(library, p))
            .or_else(|| self.collections.overlay(library, p).map(|sheet| sheet.map(Message::Collections)))
            .or_else(|| self.housekeeping.overlay(library, p).map(|sheet| sheet.map(Message::Housekeeping)))
    }

    /// The app reports the cursor on a right click; place the menu there.
    pub fn place_menu(&mut self, at: Point) {
        if let Some((_, place)) = &mut self.menu {
            *place = at;
        }
    }

    /// The sort and tools sheets over the load order.
    fn sort_menu_overlay<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
        let menu = self.sort_menu?;
        let title = match menu {
            SortMenu::Collection => t!("Sort Load Order"),
            SortMenu::Tools => t!("Load Order Tools"),
        };
        let all_on = !library.state.mods.is_empty() && library.state.enabled.len() == library.state.mods.len();
        let choices: Vec<(String, String, Message)> = match menu {
            SortMenu::Collection => vec![
                (
                    t!("Smart sort"),
                    t!("Group mods into sections and choose where each one belongs"),
                    Message::OpenSort,
                ),
                (t!("A–Z"), t!("Sort by name, keeping dependencies in order"), Message::SortAlphabetical),
                (t!("Dependencies"), t!("Move each mod after the mods it depends on"), Message::SortDependencies),
                (
                    t!("Disabled: By name"),
                    t!("Order disabled mods alphabetically"),
                    Message::DisabledOrder(DisabledOrder::Name),
                ),
                (
                    t!("Disabled: Recently updated"),
                    t!("Order disabled mods by newest Workshop update"),
                    Message::DisabledOrder(DisabledOrder::RecentlyUpdated),
                ),
            ],
            SortMenu::Tools => vec![
                (
                    t!("What-If & Disabled Risk…"),
                    t!("Simulate toggling mods and review risk before launching"),
                    Message::WhatIf(whatif_view::Message::Open),
                ),
                (
                    t!("Find Compatibility Patches…"),
                    t!("Search Steam Workshop for patches between enabled mods"),
                    Message::FindPatches,
                ),
                (
                    t!("Select All Shown"),
                    t!("Select every mod matching the current search and filter"),
                    Message::Bulk(bulk_view::Message::SelectShown),
                ),
                (
                    if all_on { t!("Disable all mods") } else { t!("Enable all mods") },
                    if all_on {
                        t!("Turn off every mod in this collection (undoable with Ctrl+Z)")
                    } else {
                        t!("Turn on every installed mod in this collection")
                    },
                    Message::ToggleAll,
                ),
            ],
        };
        let options = choices
            .into_iter()
            .map(|(label, tip, message)| {
                let on = matches!(
                    &message,
                    Message::DisabledOrder(order) if *order == library.settings.disabled_order
                );
                button(
                    row![
                        text(label).size(14).color(c(if on { p.on_window } else { p.muted })),
                        space().width(Fill),
                        text(tip).size(11).color(c(p.muted)),
                    ]
                    .spacing(12)
                    .align_y(iced::Center),
                )
                .width(Fill)
                .padding([10, 14])
                .on_press(message)
                .style(move |_, s| if on { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
                .into()
            })
            .collect::<Vec<Element<'a, Message>>>();
        let card = container(
            column![
                row![
                    text(title).size(20).width(Fill),
                    button(text(t!("Close")).size(13))
                        .padding([6, 12])
                        .on_press(Message::CloseSortMenu)
                        .style(move |_, s| ghost(p.on_window, s)),
                ]
                .align_y(iced::Center),
                column(options).spacing(6),
            ]
            .spacing(16),
        )
        .padding(22)
        .width(460)
        .max_height(560)
        .style(move |_| container::Style {
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                offset: Vector::new(0.0, 12.0),
                blur_radius: 40.0,
            },
            ..surface(p.container_high, p.on_window, 24.0)
        });
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
            background: Some(iced::Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
            ..Default::default()
        }))
        .on_press(Message::CloseSortMenu);
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }

    /// The sheet that says what deleting a local mod removes, and asks first.
    fn delete_overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        if let Some(name) = &self.removing {
            let card = container(text(tf!("Deleting “{name}”…", name = name)).size(16))
                .padding(24)
                .style(move |_| surface(p.container_high, p.on_window, 28.0));
            let scrim = container(space()).width(Fill).height(Fill).style(|_| container::Style {
                background: Some(iced::Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
                ..Default::default()
            });
            return Some(stack![mouse_area(scrim), container(opaque(card)).center(Fill)].into());
        }
        let (name, plan) = self.deleting.as_ref()?;
        let path = |label: String, value: String| column![text(label).size(11).color(c(p.muted)), text(value).font(MONO).size(12)].spacing(2);
        let mut removed = column![].spacing(10);
        match &plan.descriptor {
            Some(file) => removed = removed.push(path(t!("Descriptor file"), file.display().to_string())),
            None => removed = removed.push(text(t!("The descriptor file is already gone.")).size(13).color(c(p.muted))),
        }
        match &plan.content {
            Some(dir) => removed = removed.push(path(t!("Mod files"), dir.display().to_string())),
            None => removed = removed.push(text(t!("There are no mod files in the mod folder.")).size(13).color(c(p.muted))),
        }
        let mut body = column![
            text(tf!("Delete “{name}”?", name = name)).size(20),
            text(t!("This removes it from your mods and from the load order. A copy of what is removed is moved to the app's backups folder, so you can still get it back from there.")).size(13).color(c(p.muted)),
            container(removed).padding([12, 14]).width(Fill).style(move |_| surface(p.container, p.on_window, 20.0)),
        ]
        .spacing(14);
        if let Some((kept, reason)) = &plan.kept {
            body = body.push(
                text(tf!("Not removed, because {reason}: {path}", reason = reason, path = kept.display()))
                    .size(12)
                    .color(c(p.warning)),
            );
        }
        let actions = row![
            space().width(Fill),
            button(text(t!("Cancel")).size(14))
                .padding([10, 18])
                .on_press(Message::CancelDelete)
                .style(move |_, s| ghost(p.on_window, s)),
            button(text(t!("Delete")).size(14).color(c(p.on_error)))
                .padding([10, 18])
                .on_press(Message::ConfirmDelete)
                .style(move |_, s| pill(p.error, p.on_error, s)),
        ]
        .spacing(8);
        let card = container(body.push(actions)).padding(24).width(560).style(move |_| container::Style {
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                offset: Vector::new(0.0, 12.0),
                blur_radius: 40.0,
            },
            ..surface(p.container_high, p.on_window, 28.0)
        });
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
            background: Some(iced::Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
            ..Default::default()
        }))
        .on_press(Message::CancelDelete);
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }

    /// A mod's row menu, with the same actions as the details pane. Selection
    /// and the bulk bar are left alone until an action is chosen.
    fn row_menu<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
        let (i, at) = self.menu?;
        let m = library.state.mods.get(i)?;
        let pos = library.state.enabled.iter().position(|&e| e == i);
        let patch = drukhal_core::merge::patch::is_patch(&m.id);
        let item = |label: String, glyph: &'static [u8], message: Message| -> Element<'a, Message> {
            button(
                row![icon(glyph, 16, p.on_window), text(label).size(13).width(Fill)]
                    .spacing(10)
                    .align_y(iced::Center),
            )
            .width(Fill)
            .padding([9, 12])
            .on_press(message)
            .style(move |_, s| {
                let mut st = ghost(p.on_window, s);
                st.border.radius = 10.0.into();
                st
            })
            .into()
        };
        let danger = |label: String, glyph: &'static [u8], message: Message| -> Element<'a, Message> {
            button(
                row![icon(glyph, 16, p.error), text(label).size(13).color(c(p.error)).width(Fill)]
                    .spacing(10)
                    .align_y(iced::Center),
            )
            .width(Fill)
            .padding([9, 12])
            .on_press(message)
            .style(move |_, s| {
                let mut st = ghost(p.error, s);
                st.border.radius = 10.0.into();
                st
            })
            .into()
        };
        let mut items = column![
            container(text(name(library, i)).size(13).color(c(p.muted))).padding([6, 12]),
            item(t!("Open details"), icons::LIST, Message::ShowDetails(i)),
            item(t!("Rename…"), icons::SWAP, Message::EditAlias(i)),
            item(
                if library.settings.notes.contains_key(&m.id) {
                    t!("Edit note…")
                } else {
                    t!("Add note…")
                },
                icons::SWAP,
                Message::EditNote(i)
            ),
        ]
        .spacing(2);
        if m.content.is_some() {
            items = items.push(item(t!("Open Folder"), icons::FOLDER, Message::OpenFolder(i)));
        }
        if pos.is_some() && requirements_to_get(&library.state.mods, &library.state.enabled, i) != (Vec::new(), Vec::new()) {
            items = items.push(item(t!("Get Required Mods"), icons::ADD, Message::GetRequirements(i)));
        }
        if self.conflict_counts.get(i).copied().unwrap_or(0) > 0 {
            items = items.push(item(t!("Show Conflicts"), icons::WARNING, Message::ShowConflicts(i)));
        }
        if let Some(id) = m.descriptor.remote_file_id {
            items = items.push(item(t!("Open in Steam"), icons::LINK, Message::OpenInSteam(id)));
            items = items.push(item(t!("Open Workshop Page in Browser"), icons::LINK, Message::OpenWorkshop(id)));
            items = items.push(item(t!("Copy Workshop Link"), icons::LINK, Message::CopyWorkshopLink(id)));
            if m.steam != Some(ItemState::Unsubscribed) {
                items = items.push(item(t!("Unsubscribe in Steam…"), icons::LINK, Message::UnsubscribeInSteam(i)));
            }
        }
        if let Some(pos) = pos {
            items = items.push(item(t!("Disable"), icons::OK, Message::Toggle(i, false)));
            if !patch {
                items = items.push(item(t!("Add section above"), icons::ADD, Message::AddSection(Some(m.id.clone()))));
                items = items.push(item(t!("Move to top"), icons::UP, Message::MoveBy(pos, -(pos as isize))));
                items = items.push(item(
                    t!("Move to bottom"),
                    icons::DOWN_ARROW,
                    Message::MoveBy(pos, library.state.enabled.len() as isize - pos as isize - 1),
                ));
                let live = (pos + 1).to_string();
                let field = text_input("", self.position_input.as_deref().unwrap_or(&live))
                    .on_input(Message::PositionInput)
                    .on_submit(Message::MoveToTyped(pos))
                    .size(13)
                    .padding([6, 10])
                    .width(70)
                    .style(move |_, s| crate::style::input_field(p, s));
                items = items.push(
                    container(
                        row![
                            text(t!("Load position")).size(13).width(Fill),
                            tooltip(
                                field,
                                container(text(t!("Load position: type a number to move this mod there")).size(12))
                                    .padding([6, 10])
                                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                                tooltip::Position::Bottom
                            )
                        ]
                        .align_y(iced::Center),
                    )
                    .padding([4, 12]),
                );
                if pos > 0 {
                    items = items.push(item(t!("Move up"), icons::UP, Message::MoveBy(pos, -1)));
                }
                if pos + 1 < library.state.enabled.len() {
                    items = items.push(item(t!("Move down"), icons::DOWN_ARROW, Message::MoveBy(pos, 1)));
                }
            }
        } else {
            items = items.push(item(t!("Enable"), icons::OK, Message::Toggle(i, true)));
        }
        if let Some(game) = library.game_version() {
            let supported = m.descriptor.game_version();
            if !supported.is_empty() && !drukhal_core::mods::checks::version_matches(supported, game) {
                let is_fine = library.settings.is_fine_for(&m.id, game);
                let short = format!("v{}", drukhal_core::mods::game_update::major_minor(game));
                let label = if is_fine {
                    t!("Unmark as Fine")
                } else {
                    tf!("Mark as Fine for {version}", version = short)
                };
                items = items.push(item(label, icons::OK, Message::MarkFine(i, !is_fine)));
            }
        }
        if mods::remove::can_delete(m) {
            items = items.push(danger(t!("Delete…"), icons::TRASH, Message::AskDelete(i)));
        }
        let card = container(
            scrollable(items)
                .height(Length::Shrink)
                .direction(scrollable::Direction::Vertical(scrollable::Scrollbar::new().spacing(6))),
        )
        .padding(6)
        .width(300)
        .style(move |_| container::Style {
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.35),
                offset: Vector::new(0.0, 8.0),
                blur_radius: 24.0,
            },
            ..surface(p.container_high, p.on_window, 16.0)
        });
        let padded = container(card).padding(iced::Padding {
            bottom: 8.0,
            right: 8.0,
            ..iced::Padding::ZERO
        });
        let away = mouse_area(container(space()).width(Fill).height(Fill))
            .on_press(Message::CloseMenu)
            .on_right_press(Message::CloseMenu);
        Some(stack![away, pin(padded).x(at.x).y(at.y).width(Fill).height(Fill)].into())
    }

    /// The details pane's name and note editors, and its quick actions.
    fn details(&mut self, library: &mut Library, message: mod_details::Message) -> Notice {
        match message {
            mod_details::Message::Alias(name) => {
                self.alias = name;
                None
            }
            action @ (mod_details::Message::SaveAlias | mod_details::Message::ClearAlias) => {
                let i = self.selected.filter(|&i| i < library.state.mods.len())?;
                let m = library.mod_at(i);
                let (id, real) = (m.id.clone(), mods::display_name(m).trim().to_owned());
                let name = if matches!(action, mod_details::Message::ClearAlias) {
                    String::new()
                } else {
                    self.alias.trim().to_owned()
                };
                if name.is_empty() || name == real {
                    library.settings.aliases.remove(&id);
                    self.alias.clear();
                } else {
                    library.settings.aliases.insert(id, name.clone());
                    self.alias = name;
                }
                library.save_settings().err().map(|e| (e, true))
            }
            mod_details::Message::Note(action) => {
                self.note.perform(action);
                None
            }
            action @ (mod_details::Message::SaveNote | mod_details::Message::RemoveNote) => {
                let i = self.selected.filter(|&i| i < library.state.mods.len())?;
                let id = library.mod_at(i).id.clone();
                let note = if matches!(action, mod_details::Message::RemoveNote) {
                    String::new()
                } else {
                    self.note.text().trim().to_owned()
                };
                if note.is_empty() {
                    library.settings.notes.remove(&id);
                } else {
                    library.settings.notes.insert(id, note.clone());
                }
                self.note = text_editor::Content::with_text(&note);
                library.save_settings().err().map(|e| (e, true))
            }
            action @ (mod_details::Message::Up | mod_details::Message::Down) => {
                let i = self.selected?;
                let pos = library.state.enabled.iter().position(|&e| e == i)?;
                let by = if matches!(action, mod_details::Message::Up) { -1 } else { 1 };
                self.update(library, Message::MoveBy(pos, by)).1
            }
            mod_details::Message::SortDependencies => self.update(library, Message::SortDependencies).1,
            mod_details::Message::GetRequired => {
                let i = self.selected?;
                self.update(library, Message::GetRequirements(i)).1
            }
            mod_details::Message::NotNeeded(steam_id) => {
                let name = library
                    .state
                    .mods
                    .iter()
                    .flat_map(|m| &m.requires)
                    .find(|r| r.steam_id == steam_id)
                    .map(|r| r.name.clone());
                library.settings.ignored_requirements.insert(steam_id);
                for m in &mut library.state.mods {
                    m.requires.retain(|r| r.steam_id != steam_id);
                }
                let name = name.unwrap_or_else(|| tf!("Workshop item {id}", id = steam_id));
                self.dismissed = Some((steam_id, name.clone()));
                match library.save_settings() {
                    // The details pane keeps an Undo card, like the
                    // toast the notice below stands in for.
                    Ok(()) => Some((tf!("“{name}” is no longer treated as required", name = name), false)),
                    Err(e) => Some((e, true)),
                }
            }
            mod_details::Message::UndoNotNeeded(steam_id) => {
                self.dismissed = None;
                library.settings.ignored_requirements.remove(&steam_id);
                let cache = mods::requirements::Cache::load(&mods::requirements::Cache::path());
                cache.apply(&mut library.state.mods, &library.settings.ignored_requirements);
                library.save_settings().err().map(|e| (e, true))
            }
            mod_details::Message::MarkFine(fine) => self.selected.and_then(|i| self.mark_fine(library, i, fine)),
            // The app shows the Conflicts page.
            mod_details::Message::ReviewMerges => None,
            mod_details::Message::ShowLogs => {
                self.view = View::Logs;
                None
            }
            mod_details::Message::Delete => self.selected.and_then(|i| self.update(library, Message::AskDelete(i)).1),
            mod_details::Message::Folder => self.selected.and_then(|i| self.update(library, Message::OpenFolder(i)).1),
            mod_details::Message::Workshop => {
                let id = self.selected.and_then(|i| library.mod_at(i).descriptor.remote_file_id);
                id.and_then(|id| self.update(library, Message::OpenWorkshop(id)).1)
            }
        }
    }

    fn mark_fine(&mut self, library: &mut Library, i: usize, fine: bool) -> Notice {
        self.menu = None;
        let game = library.game_version()?.to_owned();
        let m = library.state.mods.get(i)?;
        let id = m.id.clone();
        let label = name(library, i).to_owned();
        let short = format!("v{}", drukhal_core::mods::game_update::major_minor(&game));
        library.settings.set_fine_for(&id, &game, fine);
        if let Err(e) = library.save_settings() {
            return Some((e, true));
        }
        library.recheck();
        self.refresh(library);
        let msg = if fine {
            tf!("Marked “{name}” as fine for {version}", name = label, version = short)
        } else {
            tf!("Unmarked “{name}” as fine", name = label)
        };
        Some((msg, false))
    }

    /// The name of the mod being dragged, for the app to draw by the cursor.
    pub fn dragging<'a>(&self, library: &'a Library) -> Option<&'a str> {
        let i = *library.state.enabled.get(self.drag?.from)?;
        Some(name(library, i))
    }

    pub fn header_actions<'a>(&'a self, library: &'a Library, p: &'a Palette, _tight: bool) -> Element<'a, Message> {
        let save = button(centered(
            row![
                icon(icons::OK, 15, if library.state.dirty { p.on_window } else { p.muted }),
                text(if library.state.dirty { t!("Save") } else { t!("Saved") })
                    .size(13)
                    .color(c(if library.state.dirty { p.on_window } else { p.muted }))
            ]
            .spacing(6)
            .align_y(iced::Center),
            36.0,
        ))
        .padding([0, 12])
        .on_press_maybe(library.state.dirty.then_some(Message::Save))
        .style(move |_, s| {
            if library.state.dirty {
                pill(p.secondary, p.on_window, s)
            } else {
                pill(p.container, p.muted, s)
            }
        });
        let resume = button(centered(
            row![icon(icons::PLAY, 14, p.on_window), text(t!("Continue")).size(13)]
                .spacing(6)
                .align_y(iced::Center),
            36.0,
        ))
        .padding([0, 12])
        .on_press_maybe(library.game.is_some().then_some(Message::Launch { resume: true }))
        .style(move |_, s| pill(p.secondary, p.on_window, s));
        let launch = button(centered(
            row![icon(icons::PLAY, 15, p.on_accent), text(t!("Launch Stellaris")).size(13).color(c(p.on_accent))]
                .spacing(6)
                .align_y(iced::Center),
            36.0,
        ))
        .padding([0, 14])
        .on_press_maybe(library.game.is_some().then_some(Message::Launch { resume: false }))
        .style(move |_, s| pill(p.accent, p.on_accent, s));
        row![save, resume, launch].spacing(6).align_y(iced::Center).into()
    }

    pub fn status(&self, library: &Library) -> String {
        let game = library
            .game_version()
            .map_or_else(|| t!("Stellaris not found"), |v| tf!("Stellaris {version}", version = v));
        tf!(
            "{installed} mods installed · {on} in the load order · {game}",
            installed = library.state.mods.len(),
            on = library.state.enabled.len(),
            game = game
        )
    }

    /// Ctrl+F: shows the load order, whose search is the one that filters
    /// mods, and puts the cursor in it.
    pub fn focus_search(&mut self) -> Task<Message> {
        self.view = View::LoadOrder;
        iced::widget::operation::focus(SEARCH_INPUT)
    }

    /// Which page the rail has selected.
    pub fn page(&self) -> View {
        self.view
    }

    /// Selects a page, for the app to show another module's.
    pub fn show(&mut self, view: View) {
        self.view = view;
    }

    /// Jumps to Load Order and focuses mod `i` (used by the Ctrl+K omni-bar).
    pub fn select_mod(&mut self, library: &Library, i: usize) {
        if i >= library.state.mods.len() {
            return;
        }
        self.view = View::LoadOrder;
        self.filter = filter::View::All;
        self.search.clear();
        self.bulk.clear();
        self.selected = Some(i);
        self.sync_details(library);
    }

    /// Number of enabled mods currently flagged as outdated for this game version.
    pub fn outdated_count(&self, library: &Library) -> usize {
        library
            .state
            .enabled
            .iter()
            .filter(|&&i| self.facts.get(i).is_some_and(|facts| facts.outdated))
            .count()
    }

    /// Switches to Load order filtered by outdated mods (for Health deep-links).
    pub fn filter_outdated(&mut self) {
        self.view = View::LoadOrder;
        self.filter = filter::View::Outdated;
    }

    /// The page itself, for the views this module owns. The Logs, Saves and
    /// Updates pages belong to other modules.
    pub fn body<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        match self.view {
            View::LoadOrder if library.state.mods.is_empty() => empty(library, p),
            View::LoadOrder => row![
                column![self.load_order(library, p), self.bulk.view(library, p).map(Message::Bulk)],
                self.inspector(library, p)
            ]
            .spacing(12)
            .into(),
            View::Collections => self.collections.view(library, p).map(Message::Collections),
            View::Housekeeping => self.housekeeping.view(library, p).map(Message::Housekeeping),
            View::Logs | View::Saves | View::ScriptProfile | View::Updates => space().into(),
        }
    }

    /// Whether the Smart Sort sheet is open.
    pub fn sorting(&self) -> bool {
        self.sort.is_some()
    }

    /// The Smart Sort sheet over the load order, while it's open.
    fn sort_overlay<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
        let draft = self.sort.as_ref()?;
        let moved = draft.moved(&library.state);
        let body = draft.view(&library.state.mods, &library.state, p).map(Message::Sort);
        let card = container(
            column![
                row![
                    text(t!("Sort Load Order")).size(22),
                    space().width(Fill),
                    button(text(t!("Cancel")).size(13))
                        .padding([8, 14])
                        .on_press(Message::SortClose)
                        .style(move |_, s| ghost(p.on_window, s)),
                    button(text(t!("Apply")).size(13).color(c(p.on_accent)))
                        .padding([8, 16])
                        .on_press_maybe((moved > 0).then_some(Message::SortApply))
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8)
                .align_y(iced::Center),
                container(body).height(Fill),
            ]
            .spacing(12),
        )
        .padding(22)
        .width(840)
        .max_height(760)
        .style(move |_| container::Style {
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                offset: Vector::new(0.0, 12.0),
                blur_radius: 40.0,
            },
            ..surface(p.container_high, p.on_window, 24.0)
        });
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
            background: Some(iced::Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
            ..Default::default()
        }))
        .on_press(Message::SortClose);
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }

    fn load_order<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let query = Query::parse(&self.search);
        let matches = |i: usize| self.facts.get(i).is_some_and(|facts| query.matches(facts) && self.filter.matches(facts));
        let headers = !library.settings.hide_category_headers && self.filter == filter::View::All && query.is_empty();
        let mut list = column![];
        let mut shown_any = false;
        if self.filter == filter::View::All {
            let searching = !self.search.trim().is_empty();
            let separators = &library.collections.active().separators;
            let anchor_set: std::collections::HashSet<&str> = separators.iter().filter_map(|s| s.before_mod.as_deref()).collect();
            let enabled_ids: Vec<&str> = library.state.enabled.iter().map(|&i| library.state.mods[i].id.as_str()).collect();
            let section_count = |start_pos: usize| -> usize {
                let mut count = 0usize;
                for (k, &eid) in enabled_ids.iter().enumerate().skip(start_pos) {
                    if k > start_pos && anchor_set.contains(eid) {
                        break;
                    }
                    if drukhal_core::merge::patch::is_patch(eid) {
                        break;
                    }
                    count += 1;
                }
                count
            };
            let shown = library.state.enabled.iter().filter(|&&i| matches(i)).count();
            list = list.push(section(p, tf!("In the load order ({count})", count = shown)));
            let mut collapsed = false;
            let mut rendered_seps: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for (pos, &i) in library.state.enabled.iter().enumerate() {
                let mod_id = library.state.mods[i].id.as_str();
                for sep in separators.iter().filter(|s| s.before_mod.as_deref() == Some(mod_id)) {
                    rendered_seps.insert(sep.id.as_str());
                    list = list.push(self.separator_row(p, sep, section_count(pos)));
                    collapsed = sep.collapsed;
                }
                if !matches(i) {
                    continue;
                }
                if !searching && collapsed && !drukhal_core::merge::patch::is_patch(mod_id) {
                    continue;
                }
                if headers && let Some(category) = self.categories.get(i).copied().flatten() {
                    let before = pos
                        .checked_sub(1)
                        .and_then(|before| self.categories.get(library.state.enabled[before]).copied().flatten());
                    if before != Some(category) {
                        list = list.push(self.category_header(p, category, pos));
                    }
                }
                shown_any = true;
                let over = self.drag.and_then(|d| d.over).filter(|(t, _)| *t == pos);
                list = list.push(drop_line(p, over.is_some_and(|(_, below)| !below)));
                list = list.push(self.mod_row(library, p, i, Some(pos)));
                list = list.push(drop_line(p, over.is_some_and(|(_, below)| below)));
            }
            for sep in separators.iter().filter(|s| !rendered_seps.contains(s.id.as_str())) {
                list = list.push(self.separator_row(p, sep, 0));
            }
            // What the collection holds that isn't installed isn't searched,
            // so it only shows while nothing narrows the list.
            if self.search.trim().is_empty()
                && let Some(missing) = collections_view::not_installed(library, p)
            {
                list = list.push(container(missing.map(Message::Collections)).padding([8, 8]));
            }
            let disabled = library.state.disabled_in(library.settings.disabled_order, &library.settings.aliases);
            let shown = disabled.iter().filter(|&&i| matches(i)).count();
            list = list.push(section(p, tf!("Not in the load order ({count})", count = shown)));
            for i in disabled.into_iter().filter(|&i| matches(i)) {
                shown_any = true;
                list = list.push(self.mod_row(library, p, i, None));
            }
        } else {
            // One list of what the filter keeps, enabled mods still in load order.
            let shown: Vec<(usize, Option<usize>)> = library
                .state
                .enabled
                .iter()
                .enumerate()
                .filter(|&(_, &i)| matches(i))
                .map(|(pos, &i)| (i, Some(pos)))
                .chain(
                    library
                        .state
                        .disabled_in(library.settings.disabled_order, &library.settings.aliases)
                        .into_iter()
                        .filter(|&i| matches(i))
                        .map(|i| (i, None)),
                )
                .collect();
            list = list.push(section(p, tf!("{filter} ({count})", filter = self.filter.title(), count = shown.len())));
            for (i, pos) in shown {
                shown_any = true;
                list = list.push(self.mod_row(library, p, i, pos));
            }
        }
        if !shown_any {
            list = list.push(
                container(
                    column![
                        text(t!("Nothing matches.")).size(13).color(c(p.muted)),
                        button(text(t!("Clear filters")).size(12))
                            .padding([6, 12])
                            .on_press(Message::ClearFilters)
                            .style(move |_, s| pill(p.secondary, p.on_window, s)),
                    ]
                    .spacing(10),
                )
                .padding(20),
            );
        }
        let filters = row(filter::View::ALL.into_iter().map(|view| {
            let on = self.filter == view;
            let fg = if on { p.on_window } else { p.muted };
            let count = self.facts.iter().filter(|facts| view.matches(facts)).count();
            button(centered(
                row![
                    icon(filter_icon(view), 14, fg),
                    text(tf!("{label} ({count})", label = view.title(), count = count)).size(12).color(c(fg))
                ]
                .spacing(6)
                .align_y(iced::Center),
                32.0,
            ))
            .padding([0, 12])
            .on_press(Message::Filter(view))
            .style(move |_, s| filter_chip(p, on, s))
            .into()
        }))
        .spacing(6)
        .wrap();
        let sort = |label: String, message: Message, primary: bool| {
            button(centered(text(label).size(13), 34.0))
                .padding([0, 12])
                .on_press(message)
                .style(move |_, s| {
                    if primary {
                        pill(p.secondary, p.on_window, s)
                    } else {
                        filter_chip(p, false, s)
                    }
                })
        };
        let section_anchor = self
            .selected
            .filter(|i| library.state.enabled.contains(i))
            .or_else(|| library.state.enabled.first().copied())
            .map(|i| library.state.mods[i].id.clone());
        let outdated = library
            .state
            .enabled
            .iter()
            .filter(|&&i| self.facts.get(i).is_some_and(|facts| facts.outdated))
            .count();
        let outdated_button = (outdated > 0).then(|| {
            let version = library
                .game_version()
                .map_or_else(|| t!("this game"), |v| format!("v{}", drukhal_core::mods::game_update::major_minor(v)));
            button(centered(
                text(tnf!(
                    "{count} outdated ({version})…",
                    "{count} outdated ({version})…",
                    count = outdated,
                    version = version
                ))
                .size(12)
                .color(c(p.warning)),
                34.0,
            ))
            .padding([0, 10])
            .on_press(Message::OutdatedMods)
            .style(move |_, s| ghost(p.warning, s))
        });
        let game = library
            .game_version()
            .map_or_else(|| t!("Stellaris not found"), |v| tf!("Stellaris {version}", version = v));
        let search_input = text_input(&t!("Search mods (Ctrl+F)"), &self.search)
            .id(SEARCH_INPUT)
            .on_input(Message::Search)
            .padding([7, 12])
            .width(220)
            .style(move |_, s| search_field(p, s));
        let head = column![
            row![
                text(t!("Load order")).size(18),
                text(game).size(13).color(c(p.muted)),
                info_chip(
                    tf!(
                        "{on} of {installed} enabled",
                        on = library.state.enabled.len(),
                        installed = library.state.mods.len()
                    ),
                    p
                ),
                space().width(Fill),
                library.state.dirty.then(|| chip(t!("Unsaved · Ctrl+S"), p.warning)),
                search_input,
            ]
            .spacing(8)
            .align_y(iced::Center),
            row![
                sort(t!("Sort ▾"), Message::OpenSortMenu(SortMenu::Collection), true),
                sort(t!("+ Section"), Message::AddSection(section_anchor), false),
                sort(t!("Tools ▾"), Message::OpenSortMenu(SortMenu::Tools), false),
                outdated_button,
            ]
            .spacing(6)
            .align_y(iced::Center)
            .wrap(),
            filters,
        ]
        .spacing(6)
        .padding([4, 6]);
        container(
            column![
                head,
                scrollable(list)
                    .direction(scrollable::Direction::Vertical(scrollable::Scrollbar::new().spacing(6)))
                    .height(Fill)
            ]
            .spacing(8),
        )
        .width(Length::FillPortion(3))
        .height(Fill)
        .padding(12)
        .into()
    }

    /// The header above a run of mods Smart Sort puts in one section.
    fn category_header<'a>(&'a self, p: &'a Palette, category: Category, pos: usize) -> Element<'a, Message> {
        let len = self.runs.iter().find(|run| run.start == pos).map_or(1, |run| run.len);
        let manual = self.runs.iter().find(|run| run.start == pos).is_some_and(|run| run.manual);
        let moved: Element<'a, Message> = if manual {
            tooltip(
                chip(t!("moved by hand"), p.warning),
                container(text(t!("Smart Sort would put these mods elsewhere; the order is what you made.")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Top,
            )
            .into()
        } else {
            space().width(0).into()
        };
        // The header is the other way in, next to the patches it describes.
        let find: Element<'a, Message> = if category == Category::Patches {
            tooltip(
                button(text(t!("Find More…")).size(11).color(c(p.accent)))
                    .padding([2, 8])
                    .on_press(Message::FindPatches)
                    .style(move |_, s| ghost(p.accent, s)),
                container(text(t!("Search the Workshop for patches between your enabled mods")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Top,
            )
            .into()
        } else {
            space().width(0).into()
        };
        container(
            row![
                text(category.title().to_uppercase()).size(11).color(c(p.accent)),
                text(tnf!("{count} mod", "{count} mods", count = len)).size(11).color(c(p.muted)),
                moved,
                space().width(Fill),
                find,
                tooltip(
                    icon(icons::INFO, 14, p.muted),
                    container(text(category.description()).size(12))
                        .padding([6, 10])
                        .max_width(360)
                        .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                    tooltip::Position::Top
                ),
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .padding([10, 16])
        .width(Fill)
        .style(move |_| surface(p.container, p.on_window, 999.0))
        .into()
    }

    /// A mod's row; `pos` is its load position when it's in the load order.
    fn separator_row<'a>(&'a self, p: &'a Palette, sep: &'a drukhal_core::mods::collections::Separator, count: usize) -> Element<'a, Message> {
        use drukhal_core::mods::collections::SeparatorColor;
        let stripe = match sep.color {
            SeparatorColor::Slate => p.muted,
            SeparatorColor::Blue => crate::palette::Rgb::new(96, 165, 250),
            SeparatorColor::Green => p.success,
            SeparatorColor::Amber => p.warning,
            SeparatorColor::Red => p.error,
            SeparatorColor::Purple => crate::palette::Rgb::new(192, 132, 252),
        };
        let chevron = if sep.collapsed { "▸" } else { "▾" };
        let editing = self.editing_section.as_ref().filter(|(id, _)| id == &sep.id);
        let title_el: Element<'a, Message> = match editing {
            Some((_, draft)) => row![
                text_input(&t!("Section name"), draft)
                    .on_input(Message::SectionTitleEdited)
                    .on_submit(Message::CommitSectionTitle)
                    .padding([3, 8])
                    .width(220)
                    .style(move |_, s| crate::style::input_field(p, s)),
                button(text(t!("Save")).size(11))
                    .padding([3, 8])
                    .on_press(Message::CommitSectionTitle)
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
                button(text(t!("Cancel")).size(11))
                    .padding([3, 8])
                    .on_press(Message::CancelSectionEdit)
                    .style(move |_, s| ghost(p.muted, s)),
            ]
            .spacing(6)
            .align_y(iced::Center)
            .into(),
            None => button(text(sep.title.clone()).size(12).color(c(p.on_window)))
                .padding([2, 6])
                .on_press(Message::StartEditSection(sep.id.clone(), sep.title.clone()))
                .style(move |_, s| ghost(p.on_window, s))
                .into(),
        };
        container(
            row![
                container(space().width(4).height(20)).style(move |_| iced::widget::container::Style {
                    background: Some(iced::Background::Color(c(stripe))),
                    border: iced::Border {
                        radius: 2.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
                button(text(chevron).size(12).color(c(p.muted)))
                    .padding([2, 6])
                    .on_press(Message::ToggleSection(sep.id.clone()))
                    .style(move |_, s| ghost(p.muted, s)),
                title_el,
                chip(count.to_string(), stripe),
                space().width(Fill),
                tooltip(
                    button(container(space().width(10).height(10)).style(move |_| surface(stripe, stripe, 999.0)))
                        .padding(4)
                        .on_press(Message::CycleSectionColor(sep.id.clone()))
                        .style(move |_, s| ghost(stripe, s)),
                    container(text(t!("Cycle section color")).size(12))
                        .padding([5, 10])
                        .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                    tooltip::Position::Top,
                ),
                button(text("✕").size(11))
                    .padding([3, 7])
                    .on_press(Message::RemoveSection(sep.id.clone()))
                    .style(move |_, s| ghost(p.muted, s)),
            ]
            .spacing(6)
            .align_y(iced::Center),
        )
        .padding([4, 10])
        .width(Fill)
        .style(move |_| surface(p.container_low, p.on_window, 10.0))
        .into()
    }

    fn mod_row<'a>(&'a self, library: &'a Library, p: &'a Palette, i: usize, pos: Option<usize>) -> Element<'a, Message> {
        let m = library.mod_at(i);
        let selected = self.selected == Some(i) || self.bulk.contains(i);
        let enabled = pos.is_some();
        let fg = if enabled { p.on_window } else { p.muted };
        let issues = library.issues.get(&i).map(Vec::as_slice).unwrap_or_default();
        let mut flags = row![].spacing(6);
        if let Some(issue) = issues.iter().find(|i| i.requirement.is_some()) {
            flags = flags.push(hint(chip(t!("needs a mod"), p.error), issue.message.clone(), p));
        } else if let Some(issue) = issues.iter().find(|i| i.severity == Severity::Warning) {
            flags = flags.push(hint(chip(t!("check"), p.warning), issue.message.clone(), p));
        }
        // Made for another game version: worth a glance, not an alarm.
        let supported = m.descriptor.game_version();
        let steam_id = drukhal_core::mods::collections::steam_id_of(&m.id).or(m.descriptor.remote_file_id);
        let ws_signal = steam_id.and_then(|id| library.workshop_signals.get(&id));
        if let Some(sig) = ws_signal {
            if sig.delisted {
                flags = flags.push(chip(t!("Delisted"), p.error));
            }
            if let Some(warn) = &sig.author_warning {
                flags = flags.push(hint(chip(t!("Deprecated"), p.warning), warn.clone(), p));
            }
        }
        let mismatched = library
            .game_version()
            .is_some_and(|game| !supported.is_empty() && !drukhal_core::mods::checks::version_matches(supported, game));
        let marked_fine = mismatched && library.game_version().is_some_and(|game| library.settings.is_fine_for(&m.id, game));
        if mismatched {
            if marked_fine {
                let short = library
                    .game_version()
                    .map_or_else(String::new, |g| format!("v{}", drukhal_core::mods::game_update::major_minor(g)));
                flags = flags.push(hint(chip(t!("Fine"), p.success), tf!("Marked as fine for {version}", version = short), p));
            } else if let Some(token) = ws_signal.and_then(|s| s.confirmed_for_game.as_deref()) {
                flags = flags.push(hint(
                    chip(tf!("Confirmed {token}", token = token), p.success),
                    tf!("Workshop page mentions {token}", token = token),
                    p,
                ));
            } else {
                flags = flags.push(chip(tf!("for {version}", version = supported), p.warning));
            }
        }
        if m.error.is_some() || m.content.is_none() {
            flags = flags.push(chip(t!("files missing"), p.error));
        }
        let has_error = issues.iter().any(|i| i.requirement.is_some()) || m.error.is_some() || m.content.is_none();
        let has_warning = (mismatched && !marked_fine) || issues.iter().any(|i| i.severity == Severity::Warning);
        let status_dot: Element<'a, Message> = if has_error {
            container(space().width(6).height(6)).style(move |_| surface(p.error, p.error, 999.0)).into()
        } else if has_warning {
            container(space().width(6).height(6))
                .style(move |_| surface(p.warning, p.warning, 999.0))
                .into()
        } else {
            space().width(6).height(6).into()
        };
        let draggable = pos.is_some() && !drukhal_core::merge::patch::is_patch(&m.id) && self.search.trim().is_empty() && self.filter == filter::View::All;
        let thumbnail: Element<'a, Message> = self.thumbnails.borrow_mut().widget(m, 34, p);
        let handle: Element<'a, Message> = match pos {
            Some(pos) if draggable => mouse_area(container(icon(icons::DRAG, 16, p.muted)).padding([4, 2]))
                .on_press(Message::DragStart(pos))
                .interaction(mouse::Interaction::Grab)
                .into(),
            _ => container(icon(icons::DRAG, 16, if enabled { p.outline } else { p.window }))
                .padding([4, 2])
                .into(),
        };
        let position: Element<'a, Message> = match pos {
            Some(pos) => container(text((pos + 1).to_string()).font(MONO).size(12).color(c(p.muted)))
                .center(28)
                .style(move |_| badge(p))
                .into(),
            None => space().width(28).height(28).into(),
        };
        let subtitle = match (m.source, m.descriptor.remote_file_id) {
            (Source::Workshop, Some(id)) => tf!("Workshop · {id}", id = id),
            (Source::Workshop, None) => t!("Workshop"),
            (Source::Local, _) => t!("Local mod"),
        };
        let mut marks = row![].spacing(6).align_y(iced::Center);
        if let Some(note) = library.settings.notes.get(&m.id) {
            marks = marks.push(hint(
                container(icon(icons::SWAP, 13, p.on_window))
                    .padding([4, 8])
                    .style(move |_| tile(p, true))
                    .into(),
                note.clone(),
                p,
            ));
        }
        let conflicts = self.conflict_counts.get(i).copied().unwrap_or(0);
        if conflicts > 0 {
            let label = tnf!("{count} conflict", "{count} conflicts", count = conflicts);
            let badge_btn = button(text(label).size(11).color(c(p.warning)))
                .padding([3, 8])
                .on_press(Message::ShowConflicts(i))
                .style(move |_, s| {
                    let mut st = pill(p.container.mix(p.warning, 0.16), p.warning, s);
                    st.border.radius = 999.0.into();
                    st
                });
            marks = marks.push(hint(badge_btn.into(), t!("Click to filter Conflicts to this mod"), p));
        }
        let version: Element<'a, Message> = if supported.is_empty() || mismatched {
            space().width(0).into()
        } else {
            info_chip(supported.to_owned(), p)
        };
        let content = row![
            status_dot,
            handle,
            position,
            thumbnail,
            column![
                text(name(library, i)).size(14).color(c(fg)),
                row![text(subtitle).size(11).color(c(p.muted)), version]
                    .spacing(6)
                    .align_y(iced::Center)
                    .wrap()
                    .vertical_spacing(2)
            ]
            .spacing(2)
            .width(Fill),
            marks,
            flags,
            toggler(enabled)
                .on_toggle(move |on| Message::Toggle(i, on))
                .size(20)
                .style(move |_, status| toggle_style(p, status)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        let dragged = self.is_dragged(library, i, pos);
        let row_button = button(content)
            .width(Fill)
            .padding([6, 10])
            .on_press(Message::Bulk(bulk_view::Message::Row(i)))
            .style(move |_, s| {
                let mut st = ghost(fg, s);
                if dragged {
                    // Where it was: an outline, so the gap reads as its old place.
                    st.text_color = alpha(p.on_window, 0.4);
                    st.border = iced::Border {
                        radius: crate::style::RADIUS_SM.into(),
                        width: 1.5,
                        color: c(p.outline),
                    };
                }
                st
            });
        let tiled = container(row_button).width(Fill).style(move |_| {
            if dragged {
                iced::widget::container::Style::default()
            } else {
                tile(p, selected)
            }
        });
        let row_area = mouse_area(container(tiled).padding([3, 0]))
            .on_right_press(Message::OpenMenu(i))
            .interaction(if self.drag.is_some() {
                mouse::Interaction::Grabbing
            } else {
                mouse::Interaction::ContextMenu
            });
        match pos {
            Some(pos) if self.drag.is_some() => row_area.on_move(move |pt| Message::DragOver(pos, pt.y)).into(),
            _ => row_area.into(),
        }
    }

    fn inspector<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let mut thumbnails = self.thumbnails.borrow_mut();
        let i = self.selected.filter(|&i| i < library.state.mods.len());
        let scanned = library.analysis.as_ref().is_some_and(|a| a.revision == library.state.revision);
        let extras = mod_details::Extras {
            conflicts: i.filter(|_| scanned).and_then(|i| self.conflict_counts.get(i).copied()),
            keeps_achievements: i.and_then(|i| self.facts.get(i)).is_none_or(|facts| facts.achievements),
            game_errors: i
                .and_then(|i| self.game_errors.as_ref()?.by_mod.get(&library.mod_at(i).id).copied())
                .unwrap_or(0),
            dismissed: self.dismissed.as_ref().map(|(id, name)| (*id, name.as_str())),
        };
        mod_details::inspector(library, &mut thumbnails, p, self.selected, &self.alias, &self.note, &extras).map(Message::Details)
    }

    fn drag_group(&self, library: &Library, from: usize) -> Vec<usize> {
        let Some(&from_i) = library.state.enabled.get(from) else {
            return Vec::new();
        };
        if !self.bulk.contains(from_i) || self.bulk.selected().len() <= 1 {
            return Vec::new();
        }
        self.bulk
            .selected()
            .iter()
            .copied()
            .filter(|i| library.state.enabled.contains(i) && !drukhal_core::merge::patch::is_patch(&library.state.mods[*i].id))
            .collect()
    }

    fn is_dragged(&self, library: &Library, i: usize, pos: Option<usize>) -> bool {
        let Some(d) = self.drag else { return false };
        if Some(d.from) == pos {
            return true;
        }
        pos.is_some() && self.bulk.contains(i) && library.state.enabled.get(d.from).is_some_and(|&from_i| self.bulk.contains(from_i))
    }

    fn move_selected(&self, library: &mut Library, dir: Move) -> Option<(String, bool)> {
        if !self.search.trim().is_empty() || self.filter != filter::View::All || self.view != View::LoadOrder {
            return None;
        }
        let picked: Vec<usize> = if self.bulk.selected().len() > 1 {
            self.bulk
                .selected()
                .iter()
                .copied()
                .filter(|i| library.state.enabled.contains(i) && !drukhal_core::merge::patch::is_patch(&library.state.mods[*i].id))
                .collect()
        } else {
            self.selected
                .filter(|i| library.state.enabled.contains(i) && !drukhal_core::merge::patch::is_patch(&library.state.mods[*i].id))
                .into_iter()
                .collect()
        };
        if picked.is_empty() {
            return None;
        }
        let non_patch_len = library
            .state
            .enabled
            .iter()
            .filter(|&&i| !drukhal_core::merge::patch::is_patch(&library.state.mods[i].id))
            .count();
        let before = library.state.enabled.clone();
        let moved = match dir {
            Move::Top => library.state.move_group(&picked, 0),
            Move::Bottom => library.state.move_group(&picked, non_patch_len),
            Move::Up => library
                .state
                .enabled
                .iter()
                .position(|i| picked.contains(i))
                .filter(|&first| first > 0)
                .is_some_and(|first| library.state.move_group(&picked, first - 1)),
            Move::Down => library
                .state
                .enabled
                .iter()
                .rposition(|i| picked.contains(i))
                .filter(|&last| last + 1 < non_patch_len)
                .is_some_and(|last| library.state.move_group(&picked, last + 2)),
        };
        if !moved || library.state.enabled == before {
            return None;
        }
        library.recheck();
        library.record_manual_placements(&picked)
    }

    /// The load order the credited errors are, or are about to be, worked
    /// out for; the app asks for a new read when it moves on.
    pub fn errors_revision(&self) -> Option<u64> {
        self.errors_wanted.or(self.game_errors.as_ref().map(|known| known.key)).map(|key| key.revision)
    }

    /// Reads the game's last log in the background and credits its errors
    /// to the mods, unless that's been done for this log and load order.
    /// `log_changed` says the log may have been written since the last
    /// look, which costs a look at the file.
    pub fn refresh_game_errors(&mut self, library: &Library, log_changed: bool) -> Task<Message> {
        let log = error_log::path(&library.user_dir);
        let known = self.errors_wanted.or(self.game_errors.as_ref().map(|known| known.key));
        let written = match known {
            Some(key) if !log_changed => key.written,
            _ => std::fs::metadata(&log).and_then(|m| m.modified()).ok(),
        };
        let key = ErrorsKey {
            written,
            revision: library.state.revision,
        };
        if known == Some(key) {
            return Task::none();
        }
        self.errors_wanted = Some(key);
        let mods: Vec<error_log::LogMod> = library
            .state
            .enabled
            .iter()
            .map(|&i| {
                let m = &library.state.mods[i];
                error_log::LogMod {
                    id: m.id.clone(),
                    name: library.display_name(i).to_owned(),
                    root: m.content.as_deref().and_then(mods::archive::cached),
                    steam_id: m.descriptor.remote_file_id,
                    is_patch: drukhal_core::merge::patch::is_patch(&m.id),
                }
            })
            .collect();
        Task::perform(
            async move { tokio::task::spawn_blocking(move || credit_errors(&log, &mods)).await.unwrap_or_default() },
            move |by_mod| Message::GameErrorsRead(key, by_mod),
        )
    }

    /// Unpacks zipped mods with no current unpacked copy, off the UI thread,
    /// then shows what they hold (thumbnails, categories, the patch check).
    /// The UI thread only ever looks copies up (`archive::cached`).
    pub fn unpack_zips(&self, library: &Library) -> Task<Message> {
        let contents: Vec<PathBuf> = library.state.mods.iter().filter_map(|m| m.content.clone()).collect();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let mut unpacked = 0;
                    for content in contents {
                        if mods::archive::cached(&content).is_some() {
                            continue; // a folder, or already unpacked
                        }
                        match mods::archive::files(&content) {
                            Ok(_) => unpacked += 1,
                            Err(e) => drukhal_core::diagnostics::log!("mods", "Could not unpack {}: {e}", content.display()),
                        }
                    }
                    unpacked
                })
                .await
                .unwrap_or_default()
            },
            Message::ZipsUnpacked,
        )
    }
}

/// Like a select-all checkbox: enables everything unless everything is
/// already enabled, in which case it disables everything. Says what it did.
fn toggle_all(state: &mut LoadOrder) -> Option<String> {
    let enable = state.enabled.len() < state.mods.len();
    let changed = if enable { state.disabled().len() } else { state.enabled.len() };
    if changed == 0 || !state.set_all(enable) {
        return None;
    }
    Some(if enable {
        tnf!("Enabled {count} mod", "Enabled {count} mods", count = changed)
    } else {
        tnf!("Disabled {count} mod", "Disabled {count} mods", count = changed)
    })
}

/// The name a mod goes by: the player's alias for it, else its own.
fn open_in_steam(id: u64) -> Result<(), String> {
    drukhal_core::platform::open(&steam_url(id))
        .or_else(|_| drukhal_core::platform::open(&workshop::page_url(id)))
        .map_err(|e| tf!("Could not open the Workshop page: {error}", error = e))
}

fn steam_url(id: u64) -> String {
    format!("steam://url/CommunityFilePage/{id}")
}

/// The 0-based load position for what was typed, which counts from 1 and
/// is held within the load order.
fn typed_position(typed: &str, enabled: usize) -> Option<usize> {
    let n: usize = typed.trim().parse().ok()?;
    (n >= 1 && enabled > 0).then(|| n.min(enabled) - 1)
}

/// What mod `i` still needs: installed mods that are off,
/// and Workshop ids that aren't installed at all.
fn requirements_to_get(all: &[mods::Mod], enabled: &[usize], i: usize) -> (Vec<usize>, Vec<u64>) {
    let mut to_enable = Vec::new();
    let mut missing = Vec::new();
    for r in all.get(i).map_or(&[][..], |m| &m.requires) {
        match all.iter().position(|x| x.descriptor.remote_file_id == Some(r.steam_id)) {
            Some(j) if !enabled.contains(&j) => {
                if !to_enable.contains(&j) {
                    to_enable.push(j);
                }
            }
            Some(_) => {}
            None => {
                if !missing.contains(&r.steam_id) {
                    missing.push(r.steam_id);
                }
            }
        }
    }
    (to_enable, missing)
}

fn name(library: &Library, i: usize) -> &str {
    let m = library.mod_at(i);
    library.settings.aliases.get(&m.id).map_or_else(|| mods::display_name(m), String::as_str)
}

fn toggle_style(p: &Palette, status: iced::widget::toggler::Status) -> iced::widget::toggler::Style {
    let on = matches!(
        status,
        iced::widget::toggler::Status::Active { is_toggled: true }
            | iced::widget::toggler::Status::Hovered { is_toggled: true }
            | iced::widget::toggler::Status::Disabled { is_toggled: true }
    );
    let (track, knob) = if on {
        (c(p.accent), c(p.on_accent))
    } else {
        (c(p.container_high), c(p.muted))
    };
    iced::widget::toggler::Style {
        background: iced::Background::Color(track),
        background_border_width: if on { 0.0 } else { 2.0 },
        background_border_color: c(p.outline),
        foreground: iced::Background::Color(knob),
        foreground_border_width: 0.0,
        foreground_border_color: Color::TRANSPARENT,
        text_color: None,
        border_radius: None,
        padding_ratio: 0.2,
    }
}

fn section<'a>(p: &'a Palette, label: String) -> Element<'a, Message> {
    container(text(label.to_uppercase()).size(11).color(c(p.accent))).padding([12, 16]).into()
}

fn drop_line<'a>(p: &'a Palette, at: bool) -> Element<'a, Message> {
    if at {
        container(space()).width(Fill).height(3).style(move |_| surface(p.accent, p.accent, 2.0)).into()
    } else {
        space().height(0).into()
    }
}

fn hint<'a>(content: Element<'a, Message>, message: String, p: &'a Palette) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(message).size(12))
            .padding([6, 10])
            .max_width(360)
            .style(move |_| surface(p.container_high, p.on_window, 8.0)),
        tooltip::Position::Top,
    )
    .into()
}

/// The icon for one of the sidebar's filters.
fn filter_icon(view: filter::View) -> &'static [u8] {
    match view {
        filter::View::All => icons::LIST,
        filter::View::Attention => icons::WARNING,
        filter::View::Outdated => icons::REFRESH,
        filter::View::Conflicts => icons::PATCH,
        filter::View::NoAchievements => icons::OK,
        filter::View::Disabled => icons::HIDE,
    }
}

/// The translated name of where a mod comes from.
fn source_label(source: Source) -> String {
    match source {
        Source::Workshop => t!("Workshop"),
        Source::Local => t!("Local"),
    }
}

/// For each mod the files say belongs below another, the index of that mod,
/// both indexes into the library's mods, from the last scan's relations.
fn below_map(library: &Library, state: &drukhal_core::load_order_state::State) -> HashMap<usize, usize> {
    let Some(analysis) = library.analysis.as_ref().filter(|a| a.revision == state.revision) else {
        return HashMap::new();
    };
    let index = |position: usize| analysis.ids.get(position).and_then(|id| state.mods.iter().position(|m| &m.id == id));
    // The best relation for each patch: most files replaced, then the target
    // that loads first.
    let mut best: HashMap<usize, (usize, usize)> = HashMap::new();
    for relation in drukhal_core::merge::order_check::relations(&analysis.report, &analysis.roots, &analysis.depends_on) {
        let better = best
            .get(&relation.patch)
            .is_none_or(|&(replaced, target)| (relation.replaced, std::cmp::Reverse(relation.target)) > (replaced, std::cmp::Reverse(target)));
        if better {
            best.insert(relation.patch, (relation.replaced, relation.target));
        }
    }
    best.into_iter()
        .filter_map(|(patch, (_, target))| Some((index(patch)?, index(target)?)))
        .collect()
}

fn empty<'a>(library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
    let why = match &library.error {
        Some(e) => tf!("The mods couldn't be read: {error}", error = e),
        None => tf!(
            "No mods were found in {folder}. Subscribe to some on the Workshop, or set where the game keeps its data in Preferences.",
            folder = library.user_dir.display()
        ),
    };
    container(
        column![
            text(t!("No mods yet")).size(20),
            text(why).size(13).color(c(p.muted)),
            row![
                button(text(t!("Open Preferences")).size(13).color(c(p.on_accent)))
                    .padding([8, 14])
                    .on_press(Message::OpenPreferences)
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
                button(text(t!("Reload Mods")).size(13))
                    .padding([8, 14])
                    .on_press(Message::ReloadMods)
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
            ]
            .spacing(8),
        ]
        .spacing(12)
        .max_width(640),
    )
    .padding(24)
    .width(Fill)
    .height(Fill)
    .style(move |_| crate::style::card(p))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_position_counts_from_one() {
        assert_eq!(typed_position(" 3 ", 10), Some(2));
    }

    #[test]
    fn typed_position_past_the_end_goes_last() {
        assert_eq!(typed_position("99", 10), Some(9));
    }

    #[test]
    fn typed_position_rejects_zero_and_text() {
        assert_eq!((typed_position("0", 10), typed_position("abc", 10), typed_position("", 10)), (None, None, None));
    }

    #[test]
    fn typed_position_in_an_empty_load_order_is_none() {
        assert_eq!(typed_position("1", 0), None);
    }

    #[test]
    fn steam_url_opens_the_community_file_page() {
        assert_eq!(steam_url(2271472534), "steam://url/CommunityFilePage/2271472534");
    }

    fn workshop_mod(id: &str, remote: u64, requires: &[u64]) -> mods::Mod {
        mods::Mod {
            id: id.to_owned(),
            descriptor: mods::Descriptor {
                remote_file_id: Some(remote),
                ..Default::default()
            },
            content: None,
            source: Source::Workshop,
            load_position: None,
            error: None,
            steam: None,
            requires: requires.iter().map(|&steam_id| mods::Required { steam_id, name: String::new() }).collect(),
        }
    }

    #[test]
    fn enable_all_turns_on_what_is_off_while_any_mod_is_off() {
        let mut state = LoadOrder::new(vec![workshop_mod("a", 1, &[]), workshop_mod("b", 2, &[]), workshop_mod("c", 3, &[])]);
        state.set_enabled(1, true);

        let said = toggle_all(&mut state);

        assert_eq!(said.as_deref(), Some("Enabled 2 mods"));
        assert_eq!(state.enabled.len(), 3);
    }

    #[test]
    fn enable_all_turns_everything_off_once_everything_is_on_and_can_be_undone() {
        let mut state = LoadOrder::new(vec![workshop_mod("a", 1, &[]), workshop_mod("b", 2, &[])]);
        toggle_all(&mut state);

        let said = toggle_all(&mut state);

        assert_eq!(said.as_deref(), Some("Disabled 2 mods"));
        assert!(state.enabled.is_empty());
        assert!(state.undo());
        assert_eq!(state.enabled.len(), 2);
    }

    #[test]
    fn enable_all_with_no_mods_does_nothing() {
        let mut state = LoadOrder::new(Vec::new());

        assert_eq!(toggle_all(&mut state), None);
    }

    #[test]
    fn requirements_to_get_lists_each_disabled_or_missing_one_once() {
        let all = vec![workshop_mod("a", 1, &[2, 2, 3, 3, 4]), workshop_mod("b", 2, &[]), workshop_mod("c", 3, &[])];

        let got = requirements_to_get(&all, &[0, 2], 0);

        assert_eq!(got, (vec![1], vec![4]));
    }

    fn library_with_requirement(name: &str, steam_id: u64) -> (std::path::PathBuf, Library) {
        let root = std::env::temp_dir().join(format!("drukhal-not-needed-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("user")).unwrap();
        let mut needs = workshop_mod("mod/a.mod", 1, &[steam_id]);
        needs.requires[0].name = "Library".to_owned();
        let library = Library {
            user_dir: root.join("user"),
            backup_dir: root.join("backups"),
            collections_path: root.join("collections.json"),
            settings_path: root.join("settings.json"),
            game: None,
            settings: drukhal_core::settings::Settings::default(),
            collections: drukhal_core::mods::collections::Collections::starting_with(Vec::new()),
            state: drukhal_core::load_order_state::State::new(vec![needs]),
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
        (root, library)
    }

    #[test]
    fn not_needed_says_so_and_keeps_an_undo_card() {
        let (root, mut library) = library_with_requirement("said", 7);
        let mut state = State::new(&library);

        let (_, notice) = state.update(&mut library, Message::Details(mod_details::Message::NotNeeded(7)));

        assert_eq!(notice, Some(("“Library” is no longer treated as required".to_owned(), false)));
        assert_eq!(state.dismissed, Some((7, "Library".to_owned())));
        assert!(library.state.mods[0].requires.is_empty());
        assert!(library.settings.ignored_requirements.contains(&7));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unpacked_zips_forget_what_no_mod_holds_any_more() {
        let (root, mut library) = library_with_requirement("zips", 7);
        let mut state = State::new(&library);
        let gone = root.join("gone");
        state.checksummed.insert(gone.clone(), false);

        let (_, notice) = state.update(&mut library, Message::ZipsUnpacked(1));

        // Entries no current mod reads are gone; reading the rest again is
        // the refresh the handler ends with.
        assert_eq!(notice, None);
        assert!(!state.checksummed.contains_key(&gone));

        // Nothing unpacked: nothing is forgotten either.
        state.checksummed.insert(gone.clone(), false);
        let (_, notice) = state.update(&mut library, Message::ZipsUnpacked(0));

        assert_eq!(notice, None);
        assert!(state.checksummed.contains_key(&gone));
        std::fs::remove_dir_all(root).unwrap();
    }

    fn named_mod(name: &str, remote: Option<u64>, deps: &[&str], requires: &[u64]) -> mods::Mod {
        mods::Mod {
            id: format!("mod/{name}.mod"),
            descriptor: mods::Descriptor {
                name: name.into(),
                remote_file_id: remote,
                dependencies: deps.iter().map(|s| (*s).to_owned()).collect(),
                ..Default::default()
            },
            content: None,
            source: Source::Workshop,
            load_position: None,
            error: None,
            steam: None,
            requires: requires.iter().map(|&steam_id| mods::Required { steam_id, name: String::new() }).collect(),
        }
    }

    fn library_with_mods(name: &str, mods: Vec<mods::Mod>) -> (std::path::PathBuf, Library) {
        let root = std::env::temp_dir().join(format!("drukhal-move-record-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("user")).unwrap();
        let library = Library {
            user_dir: root.join("user"),
            backup_dir: root.join("backups"),
            collections_path: root.join("collections.json"),
            settings_path: root.join("settings.json"),
            game: None,
            settings: drukhal_core::settings::Settings::default(),
            collections: drukhal_core::mods::collections::Collections::starting_with(Vec::new()),
            state: LoadOrder::new(mods),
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
        (root, library)
    }

    #[test]
    fn move_actions_record_manual_placement_and_survive_smart_sort() {
        let mut a = named_mod("A", Some(1), &[], &[]);
        a.load_position = Some(0);
        let mut b = named_mod("B", Some(2), &[], &[3]);
        b.load_position = Some(1);
        let mut c = named_mod("C", Some(3), &[], &[]);
        c.load_position = Some(2);
        let mut d = named_mod("D", Some(4), &[], &[]);
        d.load_position = Some(3);
        let (root, mut library) = library_with_mods("actions", vec![a, b, c, d]);
        let mut view = State::new(&library);

        // MoveBy to bottom (C from pos 2 to pos 3, below D) -> recorded & kept by Smart Sort.
        let _ = view.update(&mut library, Message::MoveBy(2, 1));
        assert_eq!(library.state.enabled_ids(), ["mod/A.mod", "mod/B.mod", "mod/D.mod", "mod/C.mod"]);
        assert_eq!(library.settings.placed_below.get("mod/C.mod").map(String::as_str), Some("mod/D.mod"));
        let on_disk = drukhal_core::settings::Settings::load(&library.settings_path);
        assert_eq!(on_disk.placed_below.get("mod/C.mod").map(String::as_str), Some("mod/D.mod"));

        let by_hand = smart_sort_view::by_hand_indexes(&library.state.mods, &library.settings.placed_below);
        let planned = smart_sort::plan(
            &library.state.mods,
            &library.state.enabled,
            &HashMap::new(),
            &HashMap::new(),
            &|_| false,
            &HashMap::new(),
            &by_hand,
        );
        assert_eq!(
            planned.iter().map(|p| library.state.mods[p.index].id.as_str()).collect::<Vec<_>>(),
            ["mod/A.mod", "mod/B.mod", "mod/D.mod", "mod/C.mod"]
        );

        // MoveToTyped to position #1 records TOP sentinel.
        let _ = view.update(&mut library, Message::PositionInput("1".into()));
        let _ = view.update(&mut library, Message::MoveToTyped(3));
        assert_eq!(library.state.enabled_ids(), ["mod/C.mod", "mod/A.mod", "mod/B.mod", "mod/D.mod"]);
        assert_eq!(library.settings.placed_below.get("mod/C.mod").map(String::as_str), Some(smart_sort::TOP));

        // No-op DragEnd does not overwrite `placed_below`.
        let _ = view.update(&mut library, Message::DragStart(1));
        let _ = view.update(&mut library, Message::DragOver(1, 10.0));
        let _ = view.update(&mut library, Message::DragEnd);
        assert!(!library.settings.placed_below.contains_key("mod/A.mod"));

        // Single-mod DragEnd moves D above B (below C) and records it.
        let _ = view.update(&mut library, Message::DragStart(3));
        let _ = view.update(&mut library, Message::DragOver(1, 10.0));
        let _ = view.update(&mut library, Message::DragEnd);
        assert_eq!(library.state.enabled_ids(), ["mod/C.mod", "mod/D.mod", "mod/A.mod", "mod/B.mod"]);
        assert_eq!(library.settings.placed_below.get("mod/D.mod").map(String::as_str), Some("mod/C.mod"));

        // Alt+Arrow MoveSelected moves selected B above A (below D) and records it.
        view.selected = Some(1);
        view.bulk.clear();
        let _ = view.update(&mut library, Message::MoveSelected(Move::Up));
        assert_eq!(library.state.enabled_ids(), ["mod/C.mod", "mod/D.mod", "mod/B.mod", "mod/A.mod"]);
        assert_eq!(library.settings.placed_below.get("mod/B.mod").map(String::as_str), Some("mod/D.mod"));

        // Multi-select DragEnd and Bulk(Top) record every moved mod in chain order.
        let _ = view.update(&mut library, Message::Bulk(bulk_view::Message::Row(0)));
        view.modifiers(keyboard::Modifiers::CTRL);
        let _ = view.update(&mut library, Message::Bulk(bulk_view::Message::Row(1)));
        view.modifiers(keyboard::Modifiers::NONE);
        let _ = view.update(&mut library, Message::Bulk(bulk_view::Message::Top(true)));
        assert_eq!(library.state.enabled_ids(), ["mod/B.mod", "mod/A.mod", "mod/C.mod", "mod/D.mod"]);
        assert_eq!(library.settings.placed_below.get("mod/B.mod").map(String::as_str), Some(smart_sort::TOP));
        assert_eq!(library.settings.placed_below.get("mod/A.mod").map(String::as_str), Some("mod/B.mod"));

        let _ = view.update(&mut library, Message::DragStart(0));
        let _ = view.update(&mut library, Message::DragOver(3, ROW_HEIGHT));
        let _ = view.update(&mut library, Message::DragEnd);
        assert_eq!(library.state.enabled_ids(), ["mod/C.mod", "mod/D.mod", "mod/B.mod", "mod/A.mod"]);
        assert_eq!(library.settings.placed_below.get("mod/B.mod").map(String::as_str), Some("mod/D.mod"));
        assert_eq!(library.settings.placed_below.get("mod/A.mod").map(String::as_str), Some("mod/B.mod"));

        std::fs::remove_dir_all(root).unwrap();
    }
}
