//! Collections, in the iced app: the named load orders the player switches
//! between, what can be done with them (rename, delete, duplicate, freeze,
//! merge into one mod), sharing one as a file or text, importing one from a
//! file, the game, a Launcher playset or the Workshop, and the multiplayer
//! check. The load order itself is the Mods view's business; this only
//! changes which one is in use, through `Library`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use drukhal_core::merge::bundle;
use drukhal_core::merge::collection::{self, Output};
use drukhal_core::merge::patch;
use drukhal_core::merge::snapshot;
use drukhal_core::mods::collections::{self, Collection, Shared};
use drukhal_core::mods::load_order::DlcLoad;
use drukhal_core::mods::{archive, freeze};
use drukhal_core::multiplayer::{self, Build, Comparison, FileDiff, HashCache, ModInput, Progress, Report};
use drukhal_core::paradox::{launcher_db, steam, workshop};
use iced::futures::SinkExt;
use iced::widget::{button, column, container, mouse_area, opaque, progress_bar, row, rule, scrollable, space, stack, text, text_input, toggler, tooltip};
use iced::{Background, Color, Element, Fill, Length, Shadow, Task, Vector};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{DISPLAY, MONO, c, chip, field, filled_chip, filter_chip, ghost, icon, icons, outlined, pill, segment, surface};

/// How many mods and files a comparison lists before summarising the rest.
const ROWS: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NameAction {
    New,
    Duplicate,
    Rename,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Confirm {
    Delete,
    Freeze,
    Unfreeze,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportTab {
    Game,
    Playset,
    File,
    Workshop,
    Clipboard,
}

impl ImportTab {
    const ALL: [ImportTab; 5] = [ImportTab::Game, ImportTab::Playset, ImportTab::File, ImportTab::Workshop, ImportTab::Clipboard];

    fn label(self) -> String {
        match self {
            ImportTab::Game => t!("Game's load order"),
            ImportTab::Playset => t!("Launcher playset"),
            ImportTab::File => t!("File"),
            ImportTab::Workshop => t!("Workshop collection"),
            ImportTab::Clipboard => t!("Clipboard"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Drukhal,
    Bundle,
    Irony,
    Launcher,
}

impl ExportFormat {
    const ALL: [ExportFormat; 4] = [ExportFormat::Drukhal, ExportFormat::Bundle, ExportFormat::Irony, ExportFormat::Launcher];

    fn label(self) -> String {
        match self {
            ExportFormat::Drukhal => t!("DrukhalManager file"),
            ExportFormat::Bundle => t!("With the merged patch"),
            ExportFormat::Irony => t!("Irony Mod Manager"),
            ExportFormat::Launcher => t!("Paradox Launcher"),
        }
    }

    fn extension(self) -> &'static str {
        match self {
            ExportFormat::Bundle | ExportFormat::Irony => "zip",
            ExportFormat::Drukhal | ExportFormat::Launcher => "json",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            ExportFormat::Irony => " (Irony)",
            ExportFormat::Drukhal | ExportFormat::Bundle | ExportFormat::Launcher => "",
        }
    }
}

/// What a background freeze made, for the UI thread.
#[derive(Debug, Clone)]
pub struct Frozen {
    name: String,
    frozen: BTreeMap<String, freeze::Frozen>,
}

/// What an unfreeze did.
#[derive(Debug, Clone)]
pub struct Unfroze {
    name: String,
    error: Option<String>,
}

/// What a merge wrote.
#[derive(Debug, Clone)]
pub struct Merged {
    name: String,
    active: String,
    files: usize,
}

/// The data a report or a comparison is built from, captured on the UI
/// thread so the blocking work doesn't touch the library.
#[derive(Debug, Clone)]
struct Request {
    mods: Vec<(String, Option<u64>, Option<PathBuf>)>,
    game_dir: Option<PathBuf>,
    game_version: Option<String>,
    build: Option<Build>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareFilter {
    All,
    OnlyLeft,
    OnlyRight,
    Moved,
}

enum Sheet {
    Name {
        title: String,
        action: NameAction,
        value: String,
    },
    Confirm {
        title: String,
        body: String,
        confirm: String,
        danger: bool,
        action: Confirm,
    },
    Merge {
        active: String,
        name: String,
        count: usize,
        left_out: Vec<String>,
        zip: bool,
    },
    Import {
        tab: ImportTab,
        path: String,
        link: String,
        playsets: Vec<(String, Vec<String>)>,
        picked: Option<usize>,
    },
    Export {
        name: String,
        path: String,
        format: ExportFormat,
        notes: bool,
    },
    Multiplayer {
        report: String,
        compare: String,
        all_files: bool,
        result: Option<Result<Comparison, String>>,
        theirs: String,
    },
    /// The frozen mods Steam has newer versions of, by name.
    FrozenUpdates {
        names: Vec<String>,
    },
    /// Side-by-side comparison and staging builder between two collections.
    Compare {
        left: String,
        right: String,
        staged: Vec<String>,
        undo_stack: Vec<Vec<String>>,
        filter: CompareFilter,
        new_name: String,
    },
}

pub struct State {
    sheet: Option<Sheet>,
    /// What's running in the background, for the status line.
    busy: Option<String>,
    merge_progress: Option<(usize, usize)>,
    /// The active collection's frozen mods Steam has updated since, by name.
    frozen_updates: Vec<String>,
    /// Which look at the Workshop the names above answer, so a slower one
    /// that was asked for earlier doesn't overwrite them.
    frozen_check: u64,
    /// Whether Workshop pages are still being opened one after another.
    opening: bool,
}

/// A merged patch's move and how it ended, for the collection it was made for.
#[derive(Debug, Clone)]
pub struct PatchMove {
    collection: String,
    from: patch::Target,
    to: patch::Target,
    result: Result<(), String>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Switch(String),
    /// Drop a mod that isn't installed from the active collection.
    Forget(String),
    New,
    Duplicate,
    Rename,
    Delete,
    Freeze,
    Unfreeze,
    Merge,
    /// Move the active collection's merged patch to the Extra Mod Folder, or
    /// back to the game's mod folder.
    MovePatch,
    PatchMoved(Box<PatchMove>),
    Import,
    Export,
    Multiplayer,
    Compare,
    CompareLeft(String),
    CompareRight(String),
    CompareFilter(CompareFilter),
    CompareStage(String),
    CompareAlign(String),
    CompareRemove(String),
    CompareStageAllMissing,
    CompareUndo,
    CompareReset,
    CompareNewName(String),
    CompareUpdateTarget,
    CompareCreateSwitch,
    /// The name typed in the New/Duplicate/Rename sheet.
    NameEdited(String),
    NameConfirmed,
    Confirm,
    Tab(ImportTab),
    PathEdited(String),
    /// Open the system file dialog to pick a collection file to import.
    ChooseFile,
    /// The file picked in the dialog; `None` when it was cancelled.
    FileChosen(Option<PathBuf>),
    LinkEdited(String),
    PlaysetPicked(usize),
    ImportConfirmed,
    Format(ExportFormat),
    Notes(bool),
    MergeZip(bool),
    MergeConfirmed,
    ExportConfirmed,
    CopyText,
    ReportPath(String),
    ComparePath(String),
    AllGameFiles(bool),
    SaveReport,
    CompareReport,
    ClearComparison,
    ReportSaved(Result<String, String>),
    Compared(Box<Result<(Comparison, String), String>>),
    Frozen(Box<Result<Frozen, String>>),
    Unfroze(Box<Result<Unfroze, String>>),
    Merged(Box<Result<Merged, String>>),
    MergeProgress(usize, usize),
    Fetched(Box<Result<Shared, String>>),
    Pasted(Option<String>),
    /// List the frozen mods that were updated on the Workshop, offering to unfreeze.
    ShowFrozenUpdates,
    /// The names of the frozen mods the Workshop has updated, for the
    /// numbered look at it.
    FrozenChecked(u64, Vec<String>),
    /// Open a Workshop page in the browser.
    OpenPage(u64),
    /// Open several, a moment apart so the browser isn't flooded.
    OpenPages(Vec<u64>),
    PagesOpened,
    Close,
}

/// What happened, for the app's status line.
pub type Notice = Option<(String, bool)>;

impl State {
    pub fn new() -> Self {
        Self {
            sheet: None,
            busy: None,
            merge_progress: None,
            frozen_updates: Vec::new(),
            frozen_check: 0,
            opening: false,
        }
    }

    /// Looks at the Workshop again, in the background, for updates to the
    /// active collection's frozen mods. It reads Steam's records, so it's
    /// asked for when the answer is about to be looked at, not on every
    /// change.
    pub fn refresh_frozen(&mut self, library: &Library) -> Task<Message> {
        self.frozen_check += 1;
        let frozen = library.collections.active().frozen.clone();
        if frozen.is_empty() {
            self.frozen_updates.clear();
            return Task::none();
        }
        let names: HashMap<String, String> = frozen
            .iter()
            .map(|(copy, f)| {
                (
                    copy.clone(),
                    library
                        .state
                        .mods
                        .iter()
                        .find(|m| &m.id == copy)
                        .map_or_else(|| f.steam_id.to_string(), |m| m.descriptor.name.clone()),
                )
            })
            .collect();
        let check = self.frozen_check;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let times = steam::updated_times(&steam::workshop_dirs(&drukhal_core::platform::home_dir(), steam::STELLARIS_APP_ID));
                    freeze::updated_on_workshop(&frozen, &times)
                        .into_iter()
                        .map(|copy| names[copy].clone())
                        .collect::<Vec<String>>()
                })
                .await
                .unwrap_or_default()
            },
            move |updated| Message::FrozenChecked(check, updated),
        )
    }

    /// Closes the open sheet, for Escape. Returns whether one was open.
    pub fn escape(&mut self) -> bool {
        let open = self.sheet.is_some();
        self.sheet = None;
        open
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Notice) {
        let mut notice: Notice = None;
        let mut task = Task::none();
        let refresh = matches!(message, Message::Switch(_) | Message::Frozen(_) | Message::Unfroze(_));
        match message {
            Message::Switch(name) => notice = done(library.switch_collection(&name)),
            Message::Forget(id) => {
                library.forget_mod(&id);
                notice = Some(match library.save_collections() {
                    Ok(()) => (t!("Removed it from this collection"), false),
                    Err(e) => (e, true),
                });
            }
            Message::New => {
                self.sheet = Some(Sheet::Name {
                    title: t!("New Collection"),
                    action: NameAction::New,
                    value: library.collections.unique_name(&t!("New Collection")),
                });
            }
            Message::Duplicate => {
                let active = library.collections.active.clone();
                let suggested = library.collections.unique_name(&tf!("{name} copy", name = active));
                self.sheet = Some(Sheet::Name {
                    title: t!("Duplicate Collection"),
                    action: NameAction::Duplicate,
                    value: suggested,
                });
            }
            Message::Rename => {
                self.sheet = Some(Sheet::Name {
                    title: t!("Rename Collection"),
                    action: NameAction::Rename,
                    value: library.collections.active.clone(),
                });
            }
            Message::Delete => {
                let name = library.collections.active.clone();
                let has_patch = active_has_patch(library);
                let body = if has_patch {
                    t!(
                        "The collection's load order and its merged patch are deleted; the patch is kept in DrukhalManager's backups folder. Its playset stays in the Paradox Launcher, and your mods aren't touched."
                    )
                } else {
                    t!("The collection's load order is forgotten. Its playset stays in the Paradox Launcher, and your mods aren't touched.")
                };
                self.sheet = Some(Sheet::Confirm {
                    title: tf!("Delete “{collection}”?", collection = name),
                    body,
                    confirm: t!("Delete"),
                    danger: true,
                    action: Confirm::Delete,
                });
            }
            Message::Freeze => {
                // Nothing frozen is lost by an unsaved edit: it belongs to
                // the collection the copies will replace the mods of.
                if library.state.dirty
                    && let Err(e) = library.save()
                {
                    notice = Some((e, true));
                } else {
                    let name = library.collections.active.clone();
                    let sources = freeze_sources(library);
                    if sources.is_empty() {
                        notice = Some((tf!("“{name}” has no Workshop mods to freeze", name = name), true));
                    } else {
                        let paths: Vec<&Path> = sources.iter().map(|s| s.3.as_path()).collect();
                        let size = human_size(freeze::size(&paths));
                        let body = tf!(
                            "Copies its {mods} ({size}) into local mods, and switches “{name}” to the copies, so Steam updates can't change it in the middle of a campaign. Fixes their authors publish are missed too, until you unfreeze it. Unfreezing switches back to the Workshop mods and deletes the copies.",
                            mods = tnf!("{count} Workshop mod", "{count} Workshop mods", count = sources.len()),
                            size = size,
                            name = name.clone()
                        );
                        self.sheet = Some(Sheet::Confirm {
                            title: tf!("Freeze “{name}”?", name = name.clone()),
                            body,
                            confirm: t!("Freeze"),
                            danger: false,
                            action: Confirm::Freeze,
                        });
                    }
                }
            }
            Message::Unfreeze => {
                if library.state.dirty
                    && let Err(e) = library.save()
                {
                    notice = Some((e, true));
                } else {
                    let name = library.collections.active.clone();
                    let count = library.collections.active().frozen.len();
                    let body = tf!(
                        "“{name}” switches back to the {mods}, as Steam has them now, and the copies are deleted.",
                        name = name.clone(),
                        mods = tnf!("{count} Workshop mod", "{count} Workshop mods", count = count)
                    );
                    self.sheet = Some(Sheet::Confirm {
                        title: tf!("Unfreeze “{name}”?", name = name.clone()),
                        body,
                        confirm: t!("Unfreeze"),
                        danger: false,
                        action: Confirm::Unfreeze,
                    });
                }
            }
            Message::Merge => {
                let active = library.collections.active.clone();
                let (inputs, left_out) = merge_inputs(library);
                if inputs.is_empty() {
                    notice = Some((t!("Enable some mods to merge first"), true));
                } else {
                    let name = collection::mod_name(&active, library.settings.game.merged_name.as_deref());
                    self.sheet = Some(Sheet::Merge {
                        active,
                        name,
                        count: inputs.len(),
                        left_out,
                        zip: library.settings.game.merge_to_zip,
                    });
                }
            }
            Message::MovePatch if library.moving_patch() => notice = Some((t!("The merged patch is still moving"), true)),
            Message::MovePatch => match library.plan_patch_move() {
                Err(e) => notice = Some((e, true)),
                Ok((from, to)) => {
                    // Closed while it moves, and opened again from where it ends up.
                    library.patch = None;
                    library.set_moving_patch(true);
                    let (collection, user_dir) = (library.collections.active.clone(), library.user_dir.clone());
                    self.busy = Some(tf!("Moving {name}…", name = from.name.clone()));
                    task = Task::perform(
                        async move {
                            let moved = tokio::task::spawn_blocking({
                                let (user_dir, from, to) = (user_dir, from.clone(), to.clone());
                                move || patch::relocate(&user_dir, &from, &to)
                            })
                            .await;
                            let result = match moved {
                                Ok(result) => result.map_err(|e| e.to_string()),
                                Err(_) => Err(t!("The move failed")),
                            };
                            PatchMove { collection, from, to, result }
                        },
                        |moved| Message::PatchMoved(Box::new(moved)),
                    );
                }
            },
            Message::PatchMoved(moved) => {
                self.busy = None;
                let PatchMove { collection, from, to, result } = *moved;
                notice = Some(
                    library
                        .patch_moved(&collection, &from, &to, result)
                        .map_or_else(|e| (e, true), |moved| (moved, false)),
                );
            }
            Message::Import => {
                let playsets = launcher_db::playsets(&library.user_dir).unwrap_or_default();
                self.sheet = Some(Sheet::Import {
                    tab: ImportTab::Game,
                    path: default_import_path(library),
                    link: String::new(),
                    playsets,
                    picked: None,
                });
            }
            Message::Export => {
                let name = library.collections.active.clone();
                let path = default_export_path(&name, ExportFormat::Drukhal);
                self.sheet = Some(Sheet::Export {
                    name,
                    path,
                    format: ExportFormat::Drukhal,
                    notes: false,
                });
            }
            Message::Multiplayer => {
                let name = library.collections.active.clone();
                let dir = default_dir();
                self.sheet = Some(Sheet::Multiplayer {
                    report: dir.join("multiplayer-report.json").display().to_string(),
                    compare: String::new(),
                    all_files: false,
                    result: None,
                    theirs: name,
                });
            }
            Message::Compare => {
                if library.collections.list.len() < 2 {
                    return (Task::none(), Some((t!("Need at least two collections to compare."), true)));
                }
                let right = library.collections.active.clone();
                let left = library
                    .collections
                    .list
                    .iter()
                    .find(|c| c.name != right)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| right.clone());
                let staged = library.collections.get(&right).map(|c| c.mods.clone()).unwrap_or_default();
                let new_name = library.collections.unique_name(&tf!("{name} (merged)", name = right.as_str()));
                self.sheet = Some(Sheet::Compare {
                    left,
                    right,
                    staged,
                    undo_stack: Vec::new(),
                    filter: CompareFilter::All,
                    new_name,
                });
            }
            Message::CompareLeft(name) => {
                if let Some(Sheet::Compare { left, .. }) = &mut self.sheet {
                    *left = name;
                }
            }
            Message::CompareRight(name) => {
                if let Some(Sheet::Compare {
                    right,
                    staged,
                    undo_stack,
                    new_name,
                    ..
                }) = &mut self.sheet
                {
                    *right = name.clone();
                    *staged = library.collections.get(&name).map(|c| c.mods.clone()).unwrap_or_default();
                    undo_stack.clear();
                    *new_name = library.collections.unique_name(&tf!("{name} (merged)", name = name));
                }
            }
            Message::CompareFilter(f) => {
                if let Some(Sheet::Compare { filter, .. }) = &mut self.sheet {
                    *filter = f;
                }
            }
            Message::CompareStage(id) => {
                if let Some(Sheet::Compare { left, staged, undo_stack, .. }) = &mut self.sheet
                    && let Some(src) = library.collections.get(left)
                {
                    undo_stack.push(staged.clone());
                    collections::stage_missing(staged, &src.mods, &id);
                }
            }
            Message::CompareAlign(id) => {
                if let Some(Sheet::Compare { left, staged, undo_stack, .. }) = &mut self.sheet
                    && let Some(src) = library.collections.get(left)
                {
                    undo_stack.push(staged.clone());
                    collections::align_mod(staged, &src.mods, &id);
                }
            }
            Message::CompareRemove(id) => {
                if let Some(Sheet::Compare { staged, undo_stack, .. }) = &mut self.sheet {
                    undo_stack.push(staged.clone());
                    staged.retain(|m| m != &id);
                }
            }
            Message::CompareStageAllMissing => {
                if let Some(Sheet::Compare { left, staged, undo_stack, .. }) = &mut self.sheet
                    && let Some(src) = library.collections.get(left)
                {
                    let missing: Vec<String> = src.mods.iter().filter(|id| !patch::is_patch(id) && !staged.contains(id)).cloned().collect();
                    if !missing.is_empty() {
                        undo_stack.push(staged.clone());
                        for id in missing {
                            collections::stage_missing(staged, &src.mods, &id);
                        }
                    }
                }
            }
            Message::CompareUndo => {
                if let Some(Sheet::Compare { staged, undo_stack, .. }) = &mut self.sheet
                    && let Some(prev) = undo_stack.pop()
                {
                    *staged = prev;
                }
            }
            Message::CompareReset => {
                if let Some(Sheet::Compare { right, staged, undo_stack, .. }) = &mut self.sheet {
                    undo_stack.clear();
                    *staged = library.collections.get(right).map(|c| c.mods.clone()).unwrap_or_default();
                }
            }
            Message::CompareNewName(name) => {
                if let Some(Sheet::Compare { new_name, .. }) = &mut self.sheet {
                    *new_name = name;
                }
            }
            Message::CompareUpdateTarget => {
                if let Some(Sheet::Compare { right, staged, .. }) = self.sheet.take() {
                    if right == library.collections.active {
                        let _ = library.state.set_enabled_ids(&staged);
                        library.state.pin_patch();
                        library.recheck();
                        notice = Some(match library.save() {
                            Ok(msg) => (msg, false),
                            Err(e) => (e, true),
                        });
                    } else {
                        if let Some(target) = library.collections.get_mut(&right) {
                            target.mods = staged;
                        }
                        notice = Some(match library.save_collections() {
                            Ok(()) => (tf!("Updated “{name}”.", name = right), false),
                            Err(e) => (e, true),
                        });
                    }
                }
            }
            Message::CompareCreateSwitch => {
                if let Some(Sheet::Compare { staged, new_name, .. }) = self.sheet.take() {
                    let created = library.collections.add(&new_name, staged);
                    let save_res = library.save_collections();
                    if let Err(e) = save_res {
                        notice = Some((e, true));
                    } else {
                        notice = done(library.switch_collection(&created));
                    }
                }
            }
            Message::NameEdited(value) => {
                if let Some(Sheet::Name { value: field, .. }) = &mut self.sheet {
                    *field = value;
                }
            }
            Message::NameConfirmed => {
                if let Some(Sheet::Name { action, value, .. }) = self.sheet.take() {
                    let name = value.trim().to_owned();
                    if name.is_empty() {
                        notice = Some((t!("A collection needs a name"), true));
                    } else {
                        notice = match action {
                            NameAction::New => match library.adopt_collection(Collection::new(&name, Vec::new())) {
                                Ok(added) => Some((tf!("Created “{name}”", name = added), false)),
                                Err(e) => Some((e, true)),
                            },
                            NameAction::Duplicate => {
                                let mods: Vec<String> = library.state.enabled_ids().into_iter().filter(|id| !patch::is_patch(id)).collect();
                                match library.adopt_collection(Collection::new(&name, mods)) {
                                    Ok(added) => Some((tf!("Created “{name}”", name = added), false)),
                                    Err(e) => Some((e, true)),
                                }
                            }
                            NameAction::Rename => {
                                let from = library.collections.active.clone();
                                let old_patch_id = library.collections.active().patch.as_ref().map(|f| patch::Target::new(f, &from).id());
                                match library.rename_collection(&name) {
                                    Ok(Some(to)) => {
                                        let playset_res =
                                            launcher_db::rename(&library.user_dir, &collections::playset_name(&from), &collections::playset_name(&to));
                                        let mod_res = match old_patch_id {
                                            Some(old_id) => {
                                                let target = library.patch_target();
                                                launcher_db::rename_mod(&library.user_dir, &old_id, &target.id(), &target.name, &target.root(&library.user_dir))
                                            }
                                            None => Ok(()),
                                        };
                                        match playset_res.and(mod_res) {
                                            Ok(()) => Some((tf!("Renamed “{from}” to “{to}”", from = from, to = to), false)),
                                            Err(e) => Some((tf!("Renamed, but the Paradox Launcher's playset kept its old name: {error}", error = e), true)),
                                        }
                                    }
                                    Ok(None) => None,
                                    Err(e) => Some((e, true)),
                                }
                            }
                        };
                    }
                }
            }
            Message::Confirm => {
                if let Some(Sheet::Confirm { action, .. }) = self.sheet.take() {
                    notice = match action {
                        Confirm::Delete => delete_collection(library),
                        Confirm::Freeze => {
                            let name = library.collections.active.clone();
                            let sources = freeze_sources(library);
                            let base = library.user_dir.join("mod").join(freeze::FOLDER);
                            let folder = freeze::folder_name(&name, |f| base.join(f).exists());
                            let user_dir = library.user_dir.clone();
                            let home = drukhal_core::platform::home_dir();
                            let count = sources.len();
                            self.busy = Some(tf!("Copying {mods}…", mods = tnf!("{count} mod", "{count} mods", count = count)));
                            task = Task::perform(
                                async move {
                                    tokio::task::spawn_blocking(move || {
                                        let updated = steam::updated_times(&steam::workshop_dirs(&home, steam::STELLARIS_APP_ID));
                                        let sources: Vec<freeze::Source> = sources
                                            .iter()
                                            .map(|(id, steam_id, descriptor, content)| freeze::Source {
                                                id,
                                                steam_id: *steam_id,
                                                descriptor,
                                                content,
                                            })
                                            .collect();
                                        freeze::freeze(&user_dir, &folder, &sources, &updated)
                                    })
                                    .await
                                },
                                |result| {
                                    Message::Frozen(Box::new(match result {
                                        Ok(Ok(frozen)) => Ok(Frozen { name, frozen }),
                                        Ok(Err(e)) => Err(tf!("Could not freeze the collection, so nothing changed: {error}", error = e)),
                                        Err(_) => Err(t!("Copying failed")),
                                    }))
                                },
                            );
                            None
                        }
                        Confirm::Unfreeze => {
                            let name = library.collections.active.clone();
                            let frozen = library.collections.active().frozen.clone();
                            let (user_dir, active) = (library.user_dir.clone(), name.clone());
                            task = Task::perform(
                                async move { tokio::task::spawn_blocking(move || freeze::unfreeze(&user_dir, &frozen)).await },
                                move |result| {
                                    let error = match result {
                                        Ok(Ok(())) => None,
                                        Ok(Err(e)) => Some(tf!("Some frozen copies couldn't be deleted: {error}", error = e)),
                                        Err(_) => Some(t!("Some frozen copies couldn't be deleted")),
                                    };
                                    Message::Unfroze(Box::new(Ok(Unfroze { name: active, error })))
                                },
                            );
                            None
                        }
                    };
                }
            }
            Message::Tab(tab) => {
                if let Some(Sheet::Import { tab: at, .. }) = &mut self.sheet {
                    *at = tab;
                }
            }
            Message::ChooseFile => {
                let start = match &self.sheet {
                    Some(Sheet::Import { path, .. }) => Path::new(path.trim()).parent().filter(|d| d.is_dir()).map(Path::to_path_buf),
                    _ => None,
                }
                .unwrap_or_else(default_dir);
                task = Task::perform(
                    async move {
                        rfd::AsyncFileDialog::new()
                            .set_title(t!("Import Collection"))
                            .set_directory(start)
                            .add_filter(t!("Collections (*.json, *.zip)"), &["json", "zip"])
                            .add_filter(t!("All files"), &["*"])
                            .pick_file()
                            .await
                            .map(|file| file.path().to_path_buf())
                    },
                    Message::FileChosen,
                );
            }
            Message::FileChosen(picked) => {
                if let (Some(file), Some(Sheet::Import { path, .. })) = (picked, &mut self.sheet) {
                    *path = file.display().to_string();
                }
            }
            Message::PathEdited(path) => match &mut self.sheet {
                Some(Sheet::Import { path: field, .. }) | Some(Sheet::Export { path: field, .. }) => *field = path,
                Some(Sheet::Multiplayer { report, .. }) => *report = path,
                _ => {}
            },
            Message::LinkEdited(link) => {
                if let Some(Sheet::Import { link: field, .. }) = &mut self.sheet {
                    *field = link;
                }
            }
            Message::PlaysetPicked(i) => {
                if let Some(Sheet::Import { picked, .. }) = &mut self.sheet {
                    *picked = Some(i);
                }
            }
            Message::ImportConfirmed => {
                if let Some(Sheet::Import {
                    tab,
                    path,
                    link,
                    playsets,
                    picked,
                }) = self.sheet.take()
                {
                    match tab {
                        ImportTab::Game => notice = import_game(library),
                        ImportTab::Playset => match picked.and_then(|i| playsets.get(i)) {
                            Some((name, mods)) => {
                                let name = name.strip_prefix("DrukhalManager – ").unwrap_or(name);
                                notice = match library.adopt_collection(Collection::new(name, mods.clone())) {
                                    Ok(added) => Some((tf!("Imported “{name}”", name = added), false)),
                                    Err(e) => Some((e, true)),
                                };
                            }
                            None => notice = Some((t!("Pick a playset to import"), true)),
                        },
                        ImportTab::File => notice = import_file(library, Path::new(path.trim())),
                        ImportTab::Workshop => match workshop::parse_id(&link) {
                            Some(id) => {
                                self.busy = Some(t!("Reading the collection from Steam…"));
                                task = Task::perform(async move { tokio::task::spawn_blocking(move || workshop::fetch(id)).await }, |result| {
                                    Message::Fetched(Box::new(match result {
                                        Ok(result) => result,
                                        Err(_) => Err(t!("The request failed")),
                                    }))
                                });
                            }
                            None => notice = Some((t!("That isn't a Workshop collection link or ID"), true)),
                        },
                        ImportTab::Clipboard => task = iced::clipboard::read().map(Message::Pasted),
                    }
                }
            }
            Message::Format(format) => {
                if let Some(Sheet::Export { name, path, format: at, .. }) = &mut self.sheet {
                    *at = format;
                    *path = default_export_path(name, format);
                }
            }
            Message::Notes(notes) => {
                if let Some(Sheet::Export { notes: field, .. }) = &mut self.sheet {
                    *field = notes;
                }
            }
            Message::MergeZip(zip) => {
                if let Some(Sheet::Merge { zip: field, .. }) = &mut self.sheet {
                    *field = zip;
                }
            }
            Message::MergeConfirmed => {
                if let Some(Sheet::Merge { active, name, zip, .. }) = self.sheet.take() {
                    if library.settings.game.merge_to_zip != zip {
                        library.settings.game.merge_to_zip = zip;
                        if let Err(e) = library.save_settings() {
                            drukhal_core::diagnostics::log!("collections", "Could not save the merge format: {e}");
                        }
                    }
                    let (inputs, _) = merge_inputs(library);
                    let user_dir = library.user_dir.clone();
                    let out_dir = library.settings.game.merge_dir(&user_dir);
                    let version = patch::supported_version(library.game_version());
                    let output = if zip { Output::Zip } else { Output::Folder };
                    let merge_name = name.clone();
                    self.busy = Some(tf!("Merging into “{name}”…", name = name.clone()));
                    self.merge_progress = Some((0, 0));
                    task = Task::stream(iced::stream::channel(
                        16,
                        async move |mut out: iced::futures::channel::mpsc::Sender<Message>| {
                            let mut progress_out = out.clone();
                            let result = tokio::task::spawn_blocking(move || {
                                // Zipped mods are copied from their unpacked files.
                                let inputs = inputs
                                    .into_iter()
                                    .map(|(content, replace_path)| {
                                        Ok(collection::Input {
                                            root: archive::files(&content)?,
                                            replace_path,
                                        })
                                    })
                                    .collect::<std::io::Result<Vec<_>>>()?;
                                collection::write_with_progress(&user_dir, &out_dir, &active, &merge_name, &version, &inputs, output, |done, total| {
                                    let _ = progress_out.try_send(Message::MergeProgress(done, total));
                                })
                            })
                            .await;
                            let _ = out
                                .send(Message::Merged(Box::new(match result {
                                    Ok(Ok(merged)) => Ok(Merged {
                                        name,
                                        active: merged.id,
                                        files: merged.files,
                                    }),
                                    Ok(Err(e)) => Err(tf!("Could not merge the collection: {error}", error = e)),
                                    Err(_) => Err(t!("The merge failed")),
                                })))
                                .await;
                        },
                    ));
                }
            }
            Message::ExportConfirmed => {
                if let Some(Sheet::Export { name, path, format, notes }) = self.sheet.take() {
                    notice = export_collection(library, &name, Path::new(path.trim()), format, notes);
                }
            }
            Message::CopyText => {
                if let Some(Sheet::Export { name, notes, .. }) = self.sheet.take() {
                    let shared = shared_collection(library, &name, true, notes);
                    if shared.mods.is_empty() {
                        notice = Some((t!("No mods are enabled"), true));
                    } else {
                        let count = shared.mods.len();
                        task = iced::clipboard::write(collections::to_text(&shared));
                        notice = Some((
                            tnf!(
                                "Copied “{name}” with {count} mod",
                                "Copied “{name}” with {count} mods",
                                count = count,
                                name = name
                            ),
                            false,
                        ));
                    }
                }
            }
            Message::ReportPath(path) => {
                if let Some(Sheet::Multiplayer { report, .. }) = &mut self.sheet {
                    *report = path;
                }
            }
            Message::ComparePath(path) => {
                if let Some(Sheet::Multiplayer { compare, .. }) = &mut self.sheet {
                    *compare = path;
                }
            }
            Message::AllGameFiles(all) => {
                if let Some(Sheet::Multiplayer { all_files, .. }) = &mut self.sheet {
                    *all_files = all;
                }
            }
            Message::SaveReport => {
                if let Some(Sheet::Multiplayer { report, all_files, .. }) = &self.sheet {
                    let path = PathBuf::from(report.trim());
                    let all = *all_files;
                    let request = request(library);
                    self.busy = Some(t!("Reading"));
                    task = Task::perform(
                        async move {
                            tokio::task::spawn_blocking(move || {
                                let mods = report_mods(&request)?;
                                let cache_path = HashCache::path();
                                let mut cache = HashCache::load(&cache_path);
                                let progress = Progress::default();
                                let mut report =
                                    multiplayer::report(request.game_dir.as_deref(), request.game_version.as_deref(), all, &mods, &progress, &mut cache);
                                report.build = request.build;
                                // Only a speed-up, so failing to keep it doesn't matter.
                                let _ = cache.save(&cache_path);
                                std::fs::write(&path, report.to_json()).map_err(|e| tf!("Could not save the report: {error}", error = e))?;
                                Ok::<_, String>(path.display().to_string())
                            })
                            .await
                            .map_err(|_| t!("The report couldn't be built"))?
                        },
                        Message::ReportSaved,
                    );
                }
            }
            Message::CompareReport => {
                if let Some(Sheet::Multiplayer { compare, .. }) = &self.sheet {
                    let path = PathBuf::from(compare.trim());
                    let request = request(library);
                    self.busy = Some(t!("Comparing"));
                    task = Task::perform(
                        async move {
                            tokio::task::spawn_blocking(move || {
                                let src =
                                    std::fs::read_to_string(&path).map_err(|e| tf!("Could not read {file}: {error}", file = path.display(), error = e))?;
                                // Check theirs first, so a wrong file fails at once.
                                let theirs = Report::from_json(&src)?;
                                let mods = report_mods(&request)?;
                                let mut cache = HashCache::load(&HashCache::path());
                                let mine = multiplayer::report(
                                    request.game_dir.as_deref(),
                                    request.game_version.as_deref(),
                                    theirs.all_game_files,
                                    &mods,
                                    &Progress::default(),
                                    &mut cache,
                                );
                                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                                Ok::<_, String>((multiplayer::compare(&mine, &theirs), name))
                            })
                            .await
                            .map_err(|_| t!("The comparison failed"))?
                        },
                        |result| Message::Compared(Box::new(result)),
                    );
                }
            }
            Message::ClearComparison => {
                if let Some(Sheet::Multiplayer { result, .. }) = &mut self.sheet {
                    *result = None;
                }
            }
            Message::ReportSaved(result) => {
                self.busy = None;
                notice = Some(match result {
                    Ok(path) => (tf!("Saved {name}; send it to the other players", name = path), false),
                    Err(e) => (e, true),
                });
            }
            Message::Compared(result) => {
                self.busy = None;
                match *result {
                    Ok((comparison, theirs)) => {
                        if let Some(Sheet::Multiplayer {
                            result: field, theirs: name, ..
                        }) = &mut self.sheet
                        {
                            *name = theirs;
                            *field = Some(Ok(comparison));
                        }
                    }
                    Err(e) => {
                        if let Some(Sheet::Multiplayer { result: field, .. }) = &mut self.sheet {
                            *field = Some(Err(e));
                        }
                    }
                }
            }
            Message::Frozen(result) => {
                self.busy = None;
                match *result {
                    Ok(done) => {
                        let map: HashMap<String, String> = done.frozen.iter().map(|(copy, f)| (f.workshop.clone(), copy.clone())).collect();
                        let map: HashMap<&str, &str> = map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                        if let Some(c) = library.collections.get_mut(&done.name) {
                            freeze::swap(&mut c.mods, &map);
                            c.frozen.extend(done.frozen.clone());
                        }
                        let count = done.frozen.len();
                        notice = match library
                            .save_collections()
                            .and_then(|()| library.reload_mods())
                            .and_then(|_| library.activate_collection(&done.name))
                        {
                            Ok(_) => Some((
                                tf!(
                                    "Froze “{name}”: {mods} copied",
                                    name = done.name,
                                    mods = tnf!("{count} Workshop mod", "{count} Workshop mods", count = count)
                                ),
                                false,
                            )),
                            Err(e) => Some((e, true)),
                        };
                    }
                    Err(e) => notice = Some((e, true)),
                }
            }
            Message::Unfroze(result) => {
                self.busy = None;
                match *result {
                    Ok(done) => {
                        let (mods, count) = match library.collections.get_mut(&done.name) {
                            Some(c) => {
                                let frozen = std::mem::take(&mut c.frozen);
                                let map: HashMap<&str, &str> = frozen.iter().map(|(copy, f)| (copy.as_str(), f.workshop.as_str())).collect();
                                freeze::swap(&mut c.mods, &map);
                                (c.mods.clone(), frozen.len())
                            }
                            None => (Vec::new(), 0),
                        };
                        notice = match library
                            .save_collections()
                            .and_then(|()| library.reload_mods())
                            .and_then(|_| library.activate_collection(&done.name))
                        {
                            Ok(_) => Some((
                                tf!(
                                    "Unfroze “{name}”: back to {mods}",
                                    name = done.name,
                                    mods = tnf!("{count} Workshop mod", "{count} Workshop mods", count = count)
                                ),
                                false,
                            )),
                            Err(e) => Some((e, true)),
                        };
                        if let Some(e) = done.error {
                            notice = Some((e, true));
                        }
                        let _ = mods;
                    }
                    Err(e) => notice = Some((e, true)),
                }
            }
            Message::MergeProgress(done, total) => {
                if self.merge_progress.is_some() {
                    self.merge_progress = Some((done, total));
                }
            }
            Message::Merged(result) => {
                self.busy = None;
                self.merge_progress = None;
                match *result {
                    Ok(done) => {
                        notice = match library.reload_mods() {
                            Ok(_) => {
                                if library.collections.get(&done.name).is_some() {
                                    library.collections.set_mods(&done.name, vec![done.active.clone()]);
                                } else {
                                    library.collections.add(&done.name, vec![done.active.clone()]);
                                }
                                match library.save_collections().and_then(|()| library.activate_collection(&done.name)) {
                                    Ok(_) => Some((
                                        tnf!(
                                            "Merged {count} file into “{name}”",
                                            "Merged {count} files into “{name}”",
                                            count = done.files,
                                            name = done.name
                                        ),
                                        false,
                                    )),
                                    Err(e) => Some((e, true)),
                                }
                            }
                            Err(e) => Some((e, true)),
                        };
                    }
                    Err(e) => notice = Some((e, true)),
                }
            }
            Message::Fetched(result) => {
                self.busy = None;
                notice = match *result {
                    Ok(shared) => {
                        if shared.mods.is_empty() {
                            Some((tf!("“{name}” has no mods", name = shared.name), true))
                        } else {
                            import_shared(library, &shared, None)
                        }
                    }
                    Err(e) => Some((tf!("Could not import the collection: {error}", error = e), true)),
                };
            }
            Message::Pasted(text) => {
                self.busy = None;
                match text.and_then(|text| collections::from_text(&text)) {
                    Some(shared) => notice = import_shared(library, &shared, None),
                    None => notice = Some((t!("The clipboard doesn't hold a load order"), true)),
                }
            }
            Message::FrozenChecked(check, updated) => {
                if check == self.frozen_check {
                    self.frozen_updates = updated;
                }
            }
            Message::ShowFrozenUpdates => {
                if self.frozen_updates.is_empty() {
                    notice = Some((t!("No frozen mod has been updated on the Workshop"), false));
                } else {
                    self.sheet = Some(Sheet::FrozenUpdates {
                        names: self.frozen_updates.clone(),
                    });
                }
            }
            Message::OpenPage(id) => {
                notice = drukhal_core::platform::open(&workshop::page_url(id))
                    .err()
                    .map(|e| (tf!("Could not open the Workshop page: {error}", error = e), true));
            }
            Message::OpenPages(_) if self.opening => {}
            Message::OpenPages(ids) => {
                self.opening = true;
                notice = Some((
                    tnf!(
                        "Opening {count} Workshop page in browser…",
                        "Opening {count} Workshop pages in browser…",
                        count = ids.len()
                    ),
                    false,
                ));
                task = Task::perform(
                    async move {
                        for (i, id) in ids.into_iter().enumerate() {
                            if i > 0 {
                                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            }
                            let url = workshop::page_url(id);
                            if let Err(e) = drukhal_core::platform::open(&url) {
                                drukhal_core::diagnostics::log!("app", "Could not open {url}: {e}");
                            }
                        }
                    },
                    |()| Message::PagesOpened,
                );
            }
            Message::PagesOpened => self.opening = false,
            Message::Close => self.sheet = None,
        }
        if refresh {
            task = Task::batch([task, self.refresh_frozen(library)]);
        }
        (task, notice)
    }
}

/// A result with nothing to say is no notice at all.
fn done(result: Result<String, String>) -> Notice {
    match result {
        Ok(s) if s.is_empty() => None,
        Ok(s) => Some((s, false)),
        Err(e) => Some((e, true)),
    }
}

/// Whether the active collection's merged patch has anything in it.
fn active_has_patch(library: &Library) -> bool {
    library
        .patch
        .as_ref()
        .is_some_and(|patch| !patch.merges().is_empty() || !patch.files().is_empty())
}

fn delete_collection(library: &mut Library) -> Notice {
    let name = library.collections.active.clone();
    if library.collections.list.len() <= 1 {
        return Some((t!("The last collection stays"), true));
    }
    let target = library.patch_target();
    if target.root(&library.user_dir).is_dir() {
        let (user_dir, backup_dir) = (library.user_dir.clone(), library.backup_dir.clone());
        let deleted = snapshot::take(&user_dir, &target, &backup_dir, snapshot::BEFORE_DELETING).and_then(|_| patch::delete(&user_dir, &target));
        if let Err(e) = deleted {
            return Some((
                tf!(
                    "Could not delete “{collection}”'s merged patch, so the collection was kept: {error}",
                    collection = name,
                    error = e
                ),
                true,
            ));
        }
    }
    library.collections.remove(&name);
    let next = library.collections.active.clone();
    library.state.dirty = false;
    match library.save_collections().and_then(|()| library.activate_collection(&next)) {
        Ok(_) => Some((tf!("Deleted “{name}”", name = name), false)),
        Err(e) => Some((e, true)),
    }
}

/// The Workshop mods of the load order to freeze: id, Steam id, descriptor, files.
fn freeze_sources(library: &Library) -> Vec<(String, u64, drukhal_core::mods::Descriptor, PathBuf)> {
    library
        .state
        .enabled
        .iter()
        .map(|&i| &library.state.mods[i])
        .filter(|m| m.source == drukhal_core::mods::Source::Workshop)
        .filter_map(|m| {
            let steam_id = m.descriptor.remote_file_id.or_else(|| collections::steam_id_of(&m.id))?;
            Some((m.id.clone(), steam_id, m.descriptor.clone(), m.content.clone()?))
        })
        .collect()
}

/// Each enabled mod's files and `replace_path`, for a merge.
fn merge_inputs(library: &Library) -> (Vec<(PathBuf, Vec<String>)>, Vec<String>) {
    let mut left_out = Vec::new();
    let inputs = library
        .state
        .enabled
        .iter()
        .map(|&i| &library.state.mods[i])
        .filter_map(|m| match &m.content {
            Some(content) => Some((content.clone(), m.descriptor.replace_path.clone())),
            None => {
                left_out.push(drukhal_core::mods::display_name(m).to_owned());
                None
            }
        })
        .collect();
    (inputs, left_out)
}

fn import_game(library: &mut Library) -> Notice {
    let ids = match DlcLoad::read(&library.user_dir) {
        Ok(load) if !load.enabled_mods.is_empty() => load.enabled_mods,
        Ok(_) => return Some((t!("The game's load order has no mods"), true)),
        Err(e) => return Some((tf!("Could not read the game's load order: {error}", error = e), true)),
    };
    let missing: Vec<String> = ids.iter().filter(|id| !library.state.mods.iter().any(|m| &m.id == *id)).cloned().collect();
    match library.adopt_collection(Collection::new(&t!("Game Load Order"), ids)) {
        Ok(name) => Some(missing_notice(&name, &missing)),
        Err(e) => Some((e, true)),
    }
}

fn missing_notice(name: &str, missing: &[String]) -> (String, bool) {
    if missing.is_empty() {
        return (tf!("Imported “{name}”", name = name), false);
    }
    let shown: Vec<&str> = missing.iter().take(5).map(String::as_str).collect();
    let more = missing.len().saturating_sub(shown.len());
    let list = if more > 0 {
        tf!("{mods} and {count} more", mods = shown.join(", "), count = more)
    } else {
        shown.join(", ")
    };
    (
        tnf!(
            "Imported “{name}”. {count} mod isn't installed, so it's kept in the collection for when it is: {mods}",
            "Imported “{name}”. {count} mods aren't installed, so they're kept in the collection for when they are: {mods}",
            count = missing.len(),
            name = name,
            mods = list
        ),
        false,
    )
}

fn import_file(library: &mut Library, path: &Path) -> Notice {
    if path.as_os_str().is_empty() {
        return Some((t!("Give the file to import"), true));
    }
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
        return match bundle::read(path) {
            Ok(bundle) => import_bundle(library, bundle),
            Err(e) => Some((tf!("Could not import: {error}", error = e), true)),
        };
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => return Some((tf!("Could not read the file: {error}", error = e), true)),
    };
    let shared = match serde_json::from_str::<Shared>(&text) {
        Ok(shared) => shared,
        Err(e) => match collections::from_launcher_json(&text).or_else(|| collections::from_irony_json(&text)) {
            Some(shared) => shared,
            None => return Some((tf!("Not a collection or playset file: {error}", error = e), true)),
        },
    };
    import_shared(library, &shared, None)
}

fn import_bundle(library: &mut Library, bundle: bundle::Bundle) -> Notice {
    let mut shared = bundle.collection.clone();
    let mut patch_folder = None;
    if bundle.patch_files > 0 {
        let name = library.collections.unique_name(&shared.name);
        let user_dir = library.user_dir.clone();
        let folder = patch::folder_for(&name, |f| {
            user_dir.join("mod").join(f).exists() || library.collections.list.iter().any(|c| c.patch.as_deref() == Some(f))
        });
        let target = patch::Target::new(&folder, &name);
        if let Err(e) = bundle::install_patch(&bundle, &library.user_dir, &target, &library.backup_dir) {
            return Some((tf!("Could not install the merged patch, so nothing was imported: {error}", error = e), true));
        }
        // The sharer's patch stands for this one in the load order.
        for m in shared.mods.iter_mut().filter(|m| patch::is_patch(&m.id)) {
            m.id = target.id();
            m.name = target.name.clone();
        }
        // The patch's descriptor shows up once the mods are read again.
        if let Err(e) = library.reload_mods() {
            return Some((e, true));
        }
        patch_folder = Some(folder);
    }
    import_shared(library, &shared, patch_folder)
}

/// Adds a collection from a shared one and switches to it.
fn import_shared(library: &mut Library, shared: &Shared, patch_folder: Option<String>) -> Notice {
    let mut shared = shared.clone();
    if patch_folder.is_none() {
        shared.mods.retain(|m| !patch::is_patch(&m.id));
    }
    adopt_notes(library, &shared);
    let (mut collection, missing) = collections::import(&shared, &library.state.mods);
    collection.patch = patch_folder;
    match library.adopt_collection(collection) {
        Ok(name) => Some(missing_notice(&name, &missing)),
        Err(e) => Some((e, true)),
    }
}

/// Takes the notes an imported collection came with, for mods that don't
/// have one here.
fn adopt_notes(library: &mut Library, shared: &Shared) {
    let notes = collections::imported_notes(shared, &library.state.mods, &library.settings.notes);
    if notes.is_empty() {
        return;
    }
    library.settings.notes.extend(notes);
    if let Err(e) = library.save_settings() {
        drukhal_core::diagnostics::log!("collections", "Could not save the imported notes: {e}");
    }
}

/// The collection as shared: what the current load order holds, with mods
/// that aren't installed in their places.
fn shared_collection(library: &Library, name: &str, without_patch: bool, notes: bool) -> Shared {
    let mut collection = library.collections.get(name).cloned().unwrap_or_else(|| Collection::new(name, Vec::new()));
    collection.update(library.state.enabled_ids(), &library.state.mods);
    if without_patch {
        collection.mods.retain(|id| !patch::is_patch(id));
    }
    let mut shared = collections::export(name, &collection.mods, &library.state.mods, &collection.names);
    if notes {
        collections::attach_notes(&mut shared, &library.settings.notes);
    }
    shared
}

fn export_collection(library: &mut Library, name: &str, path: &Path, format: ExportFormat, notes: bool) -> Notice {
    if path.as_os_str().is_empty() {
        return Some((t!("Give the file to write"), true));
    }
    let shared = shared_collection(library, name, format != ExportFormat::Bundle, notes);
    let count = shared.mods.len();
    let exported = tnf!(
        "Exported “{name}” with {count} mod",
        "Exported “{name}” with {count} mods",
        count = count,
        name = name
    );
    match format {
        ExportFormat::Drukhal => match serde_json::to_vec_pretty(&shared)
            .map_err(|e| e.to_string())
            .and_then(|json| std::fs::write(path, json).map_err(|e| e.to_string()))
        {
            Ok(()) => Some((exported, false)),
            Err(e) => Some((tf!("Could not export: {error}", error = e), true)),
        },
        ExportFormat::Bundle | ExportFormat::Irony => {
            let target = library.patch_target();
            let roots = library.stale_roots();
            let result = if format == ExportFormat::Bundle {
                bundle::export_validated(path, &shared, &library.user_dir, &target, Some(&roots))
            } else {
                bundle::export_irony_validated(path, &shared, &library.user_dir, &target, Some(&roots))
            };
            match result {
                Ok(0) => Some((tf!("{exported}; there's no merged patch yet", exported = exported), false)),
                Ok(files) => Some((
                    tf!(
                        "{exported} and the merged patch ({files})",
                        exported = exported,
                        files = tnf!("{count} file", "{count} files", count = files)
                    ),
                    false,
                )),
                Err(e) => Some((tf!("Could not export: {error}", error = e), true)),
            }
        }
        ExportFormat::Launcher => {
            let (json, skipped) = collections::to_launcher_json(&shared);
            match std::fs::write(path, json) {
                Ok(()) if skipped.is_empty() => Some((exported, false)),
                Ok(()) => Some((
                    tnf!(
                        "{exported}. This format only tracks Workshop mods, so this local mod was left out: {mods}",
                        "{exported}. This format only tracks Workshop mods, so these local mods were left out: {mods}",
                        count = skipped.len(),
                        exported = exported,
                        mods = skipped.join(", ")
                    ),
                    false,
                )),
                Err(e) => Some((tf!("Could not export: {error}", error = e), true)),
            }
        }
    }
}

/// The enabled mods, the game and its build, captured for the report.
fn request(library: &Library) -> Request {
    Request {
        mods: library
            .state
            .enabled
            .iter()
            .map(|&i| &library.state.mods[i])
            .map(|m| (drukhal_core::mods::display_name(m).to_owned(), m.descriptor.remote_file_id, m.content.clone()))
            .collect(),
        game_dir: library.game_dir(),
        game_version: library.game_version().map(str::to_owned),
        build: library.game.as_ref().map(|g| Build::of(&g.exe)),
    }
}

fn report_mods(request: &Request) -> Result<Vec<ModInput>, String> {
    request
        .mods
        .iter()
        .map(|(name, steam_id, content)| {
            let root = match content {
                Some(content) => Some(archive::files(content).map_err(|e| tf!("Could not unpack the files of “{name}”: {error}", name = name, error = e))?),
                None => None,
            };
            Ok(ModInput {
                name: name.clone(),
                steam_id: *steam_id,
                root,
            })
        })
        .collect()
}

fn default_dir() -> PathBuf {
    let home = drukhal_core::platform::home_dir();
    let downloads = home.join("Downloads");
    if downloads.is_dir() { downloads } else { home }
}

fn safe_file_name(name: &str) -> String {
    let safe: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = safe.trim().trim_matches('.').to_owned();
    if safe.is_empty() { "collection".to_owned() } else { safe }
}

fn export_file_name(name: &str, format: ExportFormat) -> String {
    let base = if format == ExportFormat::Irony {
        let trimmed = name.trim_end();
        let split = trimmed.len().saturating_sub(7);
        match trimmed.get(split..) {
            Some(tail) if tail.eq_ignore_ascii_case("(Irony)") => {
                let prefix = trimmed[..split].trim_end();
                if prefix.is_empty() { name } else { prefix }
            }
            _ => name,
        }
    } else {
        name
    };
    format!("{}{}.{}", safe_file_name(base), format.suffix(), format.extension())
}

fn default_export_path(name: &str, format: ExportFormat) -> String {
    default_dir().join(export_file_name(name, format)).display().to_string()
}

fn default_import_path(library: &Library) -> String {
    default_dir()
        .join(format!("{}.json", safe_file_name(&library.collections.active)))
        .display()
        .to_string()
}

/// A size for people: "1.5 GB".
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["kB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return tf!("{count} bytes", count = bytes);
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

impl State {
    /// The collections panel, with the open sheet over it when there is one.
    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        self.panel(library, p)
    }

    pub fn overlay<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.sheet.as_ref()?;
        if let Sheet::Compare {
            left,
            right,
            staged,
            undo_stack,
            filter,
            new_name,
        } = sheet
        {
            return Some(self.compare_overlay(library, p, left, right, staged, undo_stack, *filter, new_name));
        }
        let (title, body): (String, Element<'a, Message>) = match sheet {
            Sheet::Name { title, value, .. } => {
                let label = text(t!("Name")).size(12).color(c(p.muted));
                let placeholder = t!("Collection name");
                let input = text_input(&placeholder, value)
                    .on_input(Message::NameEdited)
                    .on_submit(Message::NameConfirmed)
                    .padding([10, 18])
                    .style(move |_, _| field(p, 999.0, false));
                (title.clone(), column![label, input].spacing(8).into())
            }
            Sheet::Confirm { title, body, danger, .. } => (
                title.clone(),
                text(body.as_str()).size(14).color(c(if *danger { p.error } else { p.on_window })).into(),
            ),
            Sheet::Merge {
                active,
                name,
                count,
                left_out,
                zip,
            } => {
                let mut body = tnf!(
                    "Copies the files of {count} mod in the load order into a new local mod, “{name}”, the way the game would load them, and switches to a collection holding just that mod. Your mods and “{active}” aren't changed. The merge takes as much disk space as the mods.",
                    "Copies the files of {count} mods in the load order into a new local mod, “{name}”, the way the game would load them, and switches to a collection holding just that mod. Your mods and “{active}” aren't changed. The merge takes as much disk space as the mods.",
                    count = *count,
                    name = name,
                    active = active
                );
                if library.collections.get(name).is_some() {
                    body.push_str(&tf!("\n\nIt replaces the earlier merge in “{name}”.", name = name));
                }
                if !left_out.is_empty() {
                    body.push_str(&tf!(
                        "\n\nThese mods' files weren't found, so they're left out: {mods}",
                        mods = left_out.join(", ")
                    ));
                }
                let zip_label = column![
                    text(t!("Write one zip file")).size(14),
                    text(t!(
                        "Easier to move, back up and share than thousands of files. The game reads it like a folder."
                    ))
                    .size(12)
                    .color(c(p.muted)),
                ]
                .spacing(2);
                let content = column![
                    text(body).size(14),
                    row![toggler(*zip).on_toggle(Message::MergeZip).size(20), zip_label]
                        .spacing(12)
                        .align_y(iced::Center)
                ]
                .spacing(14);
                (t!("Merge into One Mod?"), content.into())
            }
            Sheet::Import {
                tab,
                path,
                link,
                playsets,
                picked,
            } => {
                let tabs = row(ImportTab::ALL.iter().map(|&t| {
                    let on = t == *tab;
                    button(text(t.label()).size(12))
                        .padding([8, 14])
                        .on_press(Message::Tab(t))
                        .style(move |_, s| segment(p, on, false, s))
                        .into()
                }))
                .spacing(4)
                .wrap();
                let tabs = container(tabs).padding(4).style(move |_| surface(p.container_low, p.on_window, 22.0));
                let mut content = column![text(t!("Import a load order as a new collection.")).size(13).color(c(p.muted)), tabs].spacing(12);
                match tab {
                    ImportTab::Game => content = content.push(text(t!("Takes the mods the game's dlc_load.json lists, in their order, as a collection. Useful after the Paradox Launcher or another tool changed it.")).size(13).color(c(p.muted))),
                    ImportTab::Playset => {
                        if playsets.is_empty() {
                            content = content.push(text(t!("The Paradox Launcher has no playsets to import")).size(13).color(c(p.muted)));
                        } else {
                            let list = column(playsets.iter().enumerate().map(|(i, (name, mods))| {
                                let on = *picked == Some(i);
                                button(row![text(name.as_str()).size(14), space().width(Fill), chip(tnf!("{count} mod", "{count} mods", count = mods.len()), p.muted)].spacing(8).align_y(iced::Center))
                                    .width(Fill)
                                    .padding([10, 14])
                                    .on_press(Message::PlaysetPicked(i))
                                    .style(move |_, s| if on { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
                                    .into()
                            }))
                            .spacing(4);
                            content = content.push(scrollable(list).height(Length::Fixed(220.0)));
                        }
                    }
                    ImportTab::File => {
                        let placeholder = t!("Path to a DrukhalManager, Irony or Launcher file, or a bundle zip");
                        let choose = button(text(t!("Choose File…")).size(14).color(c(p.on_accent))).padding([10, 18]).on_press(Message::ChooseFile).style(move |_, s| pill(p.accent, p.on_accent, s));
                        content = content.push(row![text_input(&placeholder, path).on_input(Message::PathEdited).padding([10, 18]).style(move |_, _| field(p, 999.0, false)), choose].spacing(8).align_y(iced::Center));
                    }
                    ImportTab::Workshop => {
                        let placeholder = t!("Collection link or ID");
                        content = content.push(text_input(&placeholder, link).on_input(Message::LinkEdited).padding([10, 18]).style(move |_, _| field(p, 999.0, false)));
                    }
                    ImportTab::Clipboard => content = content.push(text(t!("Reads a load order copied from a chat or forum post, or a collection file's text.")).size(13).color(c(p.muted))),
                }
                (t!("Import Collection"), content.into())
            }
            Sheet::Export { name, path, format, notes } => {
                let formats = row(ExportFormat::ALL.iter().map(|&f| {
                    let on = f == *format;
                    button(text(f.label()).size(12))
                        .padding([8, 14])
                        .on_press(Message::Format(f))
                        .style(move |_, s| segment(p, on, false, s))
                        .into()
                }))
                .spacing(4)
                .wrap();
                let formats = container(formats).padding(4).style(move |_| surface(p.container_low, p.on_window, 22.0));
                let placeholder = t!("Path to write");
                let notes_label = column![
                    text(t!("Include your notes")).size(14),
                    text(t!("Whoever imports it sees them on mods they haven't noted themselves."))
                        .size(12)
                        .color(c(p.muted)),
                ]
                .spacing(2);
                let content = column![
                    text(tf!("Share “{name}” as a file, or copy it as text.", name = name))
                        .size(13)
                        .color(c(p.muted)),
                    formats,
                    text(t!("File")).size(12).color(c(p.muted)),
                    text_input(&placeholder, path)
                        .on_input(Message::PathEdited)
                        .padding([10, 18])
                        .style(move |_, _| field(p, 999.0, false)),
                    row![toggler(*notes).on_toggle(Message::Notes).size(20), notes_label]
                        .spacing(12)
                        .align_y(iced::Center),
                ]
                .spacing(12);
                (t!("Export Collection"), content.into())
            }
            Sheet::Multiplayer {
                report,
                compare,
                all_files,
                result,
                theirs,
            } => {
                // The result takes the whole sheet: the form would push it
                // below the fold, where it's easy to miss.
                let content: Element<'a, Message> = match result {
                    Some(Ok(comparison)) => comparison_view(comparison, theirs, p),
                    Some(Err(e)) => column![
                        text(t!("The comparison couldn't be made")).size(16),
                        text(e.as_str()).size(13).color(c(p.error)),
                    ]
                    .spacing(8)
                    .into(),
                    None => {
                        let mut form = column![
                            text(t!("Playing together needs the same game version, mods, load order and mod files. Save your report and send it to the other players, or open one of theirs to see what differs.")).size(13).color(c(p.muted)),
                            text(t!("Save my report")).size(14),
                            text_input(&t!("Path to write"), report).on_input(Message::ReportPath).padding([10, 18]).style(move |_, _| field(p, 999.0, false)),
                            row![toggler(*all_files).on_toggle(Message::AllGameFiles).size(20), column![text(t!("Include all game files")).size(14), text(t!("Also localisation, interface and graphics, to find modified or damaged files outside the multiplayer checksum. Slow the first time.")).size(12).color(c(p.muted))].spacing(2)].spacing(12).align_y(iced::Center),
                            rule::horizontal(1).style(move |_| rule::Style { color: c(p.outline.mix(p.window, 0.5)), radius: 0.0.into(), fill_mode: rule::FillMode::Full, snap: true }),
                            text(t!("Compare with a report")).size(14),
                            text_input(&t!("Path to another player's report"), compare).on_input(Message::ComparePath).padding([10, 18]).style(move |_, _| field(p, 999.0, false)),
                        ]
                        .spacing(10);
                        if library.game.as_ref().is_some_and(|g| Build::of(&g.exe) == Build::Linux) {
                            form = form.push(
                                text(tf!("Playing with Windows players: {note}", note = multiplayer::builds_differ()))
                                    .size(12)
                                    .color(c(p.warning)),
                            );
                        }
                        form.into()
                    }
                };
                (t!("Multiplayer Check"), content)
            }
            Sheet::FrozenUpdates { names } => {
                let mods = if names.len() == 1 { t!("this mod") } else { t!("these mods") };
                let list = names.iter().map(|n| format!("• {n}")).collect::<Vec<_>>().join("\n");
                let body = tf!(
                    "Steam has newer versions of {mods} than “{name}” uses:\n\n{list}\n\nThe collection keeps its copies until you unfreeze it.",
                    mods = &mods,
                    name = &library.collections.active,
                    list = &list
                );
                (t!("Updated on the Workshop"), text(body).size(14).into())
            }
            Sheet::Compare { .. } => unreachable!(),
        };
        Some(dialog_sheet(p, title, body, self.sheet_actions(p)))
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_overlay<'a>(
        &'a self,
        library: &'a Library,
        p: &'a Palette,
        left_name: &'a str,
        right_name: &'a str,
        staged: &'a [String],
        undo_stack: &'a [Vec<String>],
        filter: CompareFilter,
        new_name: &'a str,
    ) -> Element<'a, Message> {
        let left_col = library
            .collections
            .get(left_name)
            .cloned()
            .unwrap_or_else(|| Collection::new(left_name, Vec::new()));
        let right_base = library.collections.get(right_name);
        let mut staged_col = Collection::new(right_name, staged.to_vec());
        if let Some(base) = right_base {
            staged_col.names = base.names.clone();
        }
        let d = collections::diff(&left_col, &staged_col, &library.state.mods);

        let left_picker = row(library.collections.list.iter().map(|col| {
            let active = col.name == left_name;
            button(text(col.name.clone()).size(12))
                .padding([5, 10])
                .on_press(Message::CompareLeft(col.name.clone()))
                .style(move |_, s| filter_chip(p, active, s))
                .into()
        }))
        .spacing(4)
        .wrap();
        let right_picker = row(library.collections.list.iter().map(|col| {
            let active = col.name == right_name;
            button(text(col.name.clone()).size(12))
                .padding([5, 10])
                .on_press(Message::CompareRight(col.name.clone()))
                .style(move |_, s| filter_chip(p, active, s))
                .into()
        }))
        .spacing(4)
        .wrap();

        let summary = row![
            chip(tf!("+{count} only in left", count = d.only_left.len()), p.accent),
            chip(tf!("-{count} only in right", count = d.only_right.len()), p.warning),
            chip(tf!("{count} moved", count = d.moved.len()), p.muted),
            chip(tf!("{count} unchanged", count = d.same_position), p.success),
            space().width(Fill),
            button(text(t!("Stage All Missing →")).size(12))
                .padding([5, 10])
                .on_press_maybe((!d.only_left.is_empty()).then_some(Message::CompareStageAllMissing))
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
            button(text(t!("Undo")).size(12))
                .padding([5, 10])
                .on_press_maybe((!undo_stack.is_empty()).then_some(Message::CompareUndo))
                .style(move |_, s| ghost(p.on_window, s)),
            button(text(t!("Reset")).size(12))
                .padding([5, 10])
                .on_press(Message::CompareReset)
                .style(move |_, s| ghost(p.muted, s)),
        ]
        .spacing(6)
        .align_y(iced::Center);

        let filters = row![
            button(text(t!("All")).size(12))
                .padding([4, 10])
                .on_press(Message::CompareFilter(CompareFilter::All))
                .style(move |_, s| filter_chip(p, filter == CompareFilter::All, s)),
            button(text(t!("Only in left")).size(12))
                .padding([4, 10])
                .on_press(Message::CompareFilter(CompareFilter::OnlyLeft))
                .style(move |_, s| filter_chip(p, filter == CompareFilter::OnlyLeft, s)),
            button(text(t!("Only in right")).size(12))
                .padding([4, 10])
                .on_press(Message::CompareFilter(CompareFilter::OnlyRight))
                .style(move |_, s| filter_chip(p, filter == CompareFilter::OnlyRight, s)),
            button(text(t!("Moved")).size(12))
                .padding([4, 10])
                .on_press(Message::CompareFilter(CompareFilter::Moved))
                .style(move |_, s| filter_chip(p, filter == CompareFilter::Moved, s)),
        ]
        .spacing(6);

        let mut rows = column![].spacing(5);
        if matches!(filter, CompareFilter::All | CompareFilter::OnlyLeft) {
            for item in &d.only_left {
                rows = rows.push(
                    container(
                        row![
                            chip(t!("Left"), p.accent),
                            text(item.name.clone()).size(13).width(Fill),
                            text(format!("#{}", item.index + 1)).font(MONO).size(11).color(c(p.muted)),
                            button(text(t!("Stage →")).size(12))
                                .padding([4, 10])
                                .on_press(Message::CompareStage(item.id.clone()))
                                .style(move |_, s| pill(p.container_high, p.on_window, s)),
                        ]
                        .spacing(8)
                        .align_y(iced::Center),
                    )
                    .padding([6, 10])
                    .width(Fill)
                    .style(move |_| surface(p.container_high, p.on_window, 10.0)),
                );
            }
        }
        if matches!(filter, CompareFilter::All | CompareFilter::OnlyRight) {
            for item in &d.only_right {
                rows = rows.push(
                    container(
                        row![
                            chip(t!("Right"), p.warning),
                            text(item.name.clone()).size(13).width(Fill),
                            text(format!("#{}", item.index + 1)).font(MONO).size(11).color(c(p.muted)),
                            button(text(t!("Remove")).size(12))
                                .padding([4, 10])
                                .on_press(Message::CompareRemove(item.id.clone()))
                                .style(move |_, s| ghost(p.error, s)),
                        ]
                        .spacing(8)
                        .align_y(iced::Center),
                    )
                    .padding([6, 10])
                    .width(Fill)
                    .style(move |_| surface(p.container_high, p.on_window, 10.0)),
                );
            }
        }
        if matches!(filter, CompareFilter::All | CompareFilter::Moved) {
            for item in &d.moved {
                rows = rows.push(
                    container(
                        row![
                            chip(format!("{:+}", item.delta), p.muted),
                            text(item.name.clone()).size(13).width(Fill),
                            text(format!("#{} → #{}", item.left_index + 1, item.right_index + 1))
                                .font(MONO)
                                .size(11)
                                .color(c(p.muted)),
                            button(text(t!("Align →")).size(12))
                                .padding([4, 10])
                                .on_press(Message::CompareAlign(item.id.clone()))
                                .style(move |_, s| pill(p.container_high, p.on_window, s)),
                        ]
                        .spacing(8)
                        .align_y(iced::Center),
                    )
                    .padding([6, 10])
                    .width(Fill)
                    .style(move |_| surface(p.container_high, p.on_window, 10.0)),
                );
            }
        }
        if d.only_left.is_empty() && d.only_right.is_empty() && d.moved.is_empty() {
            rows = rows.push(text(t!("Both collections match.")).size(13).color(c(p.muted)));
        }

        let footer = row![
            text_input(&t!("New collection name"), new_name)
                .on_input(Message::CompareNewName)
                .padding([8, 12])
                .width(240)
                .style(move |_, _| field(p, 10.0, false)),
            button(text(t!("Create & Switch")).size(13))
                .padding([8, 14])
                .on_press_maybe((!new_name.trim().is_empty()).then_some(Message::CompareCreateSwitch))
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
            space().width(Fill),
            button(text(t!("Cancel")).size(13))
                .padding([8, 14])
                .on_press(Message::Close)
                .style(move |_, s| ghost(p.on_window, s)),
            button(text(t!("Update Target")).size(13).color(c(p.on_accent)))
                .padding([8, 16])
                .on_press(Message::CompareUpdateTarget)
                .style(move |_, s| pill(p.accent, p.on_accent, s)),
        ]
        .spacing(8)
        .align_y(iced::Center);

        let body = column![
            row![
                column![text(t!("Source (left)")).size(11).color(c(p.muted)), left_picker]
                    .spacing(4)
                    .width(Fill),
                column![text(t!("Target (right)")).size(11).color(c(p.muted)), right_picker]
                    .spacing(4)
                    .width(Fill),
            ]
            .spacing(12),
            summary,
            filters,
            scrollable(rows).height(Fill),
            footer,
        ]
        .spacing(10)
        .height(Fill);

        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(move |_| container::Style {
            background: Some(Background::Color(Color { a: 0.45, ..Color::BLACK })),
            ..container::Style::default()
        }))
        .on_press(Message::Close);

        let card = container(column![text(t!("Compare Collections")).size(20), body].spacing(12))
            .width(920)
            .height(660)
            .padding(24)
            .style(move |_| container::Style {
                shadow: Shadow {
                    color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                    offset: Vector::new(0.0, 12.0),
                    blur_radius: 36.0,
                },
                ..surface(p.container, p.on_window, 24.0)
            });

        stack![scrim, container(opaque(card)).center(Fill)].into()
    }

    /// The buttons at the bottom of the sheet.
    fn sheet_actions<'a>(&self, p: &'a Palette) -> Element<'a, Message> {
        let quiet = |label: String, message: Message| {
            button(text(label).size(14))
                .padding([10, 18])
                .on_press(message)
                .style(move |_, s| ghost(p.on_window, s))
        };
        let primary = |label: String, message: Message| {
            button(text(label).size(14).color(c(p.on_accent)))
                .padding([10, 18])
                .on_press(message)
                .style(move |_, s| pill(p.accent, p.on_accent, s))
        };
        match self.sheet.as_ref() {
            Some(Sheet::Name { .. }) => row![
                space().width(Fill),
                quiet(t!("Cancel"), Message::Close),
                primary(t!("Save"), Message::NameConfirmed)
            ]
            .spacing(8)
            .into(),
            Some(Sheet::Confirm { confirm, danger, .. }) => {
                let danger = *danger;
                let confirm_button = button(text(confirm.clone()).size(14).color(c(p.on_accent)))
                    .padding([10, 18])
                    .on_press(Message::Confirm)
                    .style(move |_, s| pill(if danger { p.error } else { p.accent }, p.on_accent, s));
                row![space().width(Fill), quiet(t!("Cancel"), Message::Close), confirm_button].spacing(8).into()
            }
            Some(Sheet::Merge { .. }) => row![
                space().width(Fill),
                quiet(t!("Cancel"), Message::Close),
                primary(t!("Merge"), Message::MergeConfirmed)
            ]
            .spacing(8)
            .into(),
            Some(Sheet::Import { .. }) => row![
                space().width(Fill),
                quiet(t!("Cancel"), Message::Close),
                primary(t!("Import"), Message::ImportConfirmed)
            ]
            .spacing(8)
            .into(),
            Some(Sheet::Export { .. }) => row![
                button(text(t!("Copy as text")).size(14))
                    .padding([10, 18])
                    .on_press(Message::CopyText)
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                space().width(Fill),
                quiet(t!("Cancel"), Message::Close),
                primary(t!("Export"), Message::ExportConfirmed),
            ]
            .spacing(8)
            .into(),
            Some(Sheet::Multiplayer { result, .. }) => {
                if result.is_some() {
                    row![
                        space().width(Fill),
                        button(text(t!("Compare another")).size(14))
                            .padding([10, 18])
                            .on_press(Message::ClearComparison)
                            .style(move |_, s| pill(p.container_high, p.on_window, s)),
                        quiet(t!("Close"), Message::Close),
                    ]
                    .spacing(8)
                    .into()
                } else {
                    row![
                        button(text(t!("Save report")).size(14))
                            .padding([10, 18])
                            .on_press(Message::SaveReport)
                            .style(move |_, s| pill(p.container_high, p.on_window, s)),
                        button(text(t!("Compare")).size(14).color(c(p.on_accent)))
                            .padding([10, 18])
                            .on_press(Message::CompareReport)
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                        space().width(Fill),
                        quiet(t!("Close"), Message::Close),
                    ]
                    .spacing(8)
                    .into()
                }
            }
            Some(Sheet::FrozenUpdates { .. }) => row![
                space().width(Fill),
                quiet(t!("Close"), Message::Close),
                primary(t!("Unfreeze…"), Message::Unfreeze)
            ]
            .spacing(8)
            .into(),
            Some(Sheet::Compare { .. }) | None => space().into(),
        }
    }

    fn panel<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let busy = self.busy.as_deref();
        let action = |label: String, glyph: &'static [u8], message: Message, primary: bool| {
            let fg = if primary { p.on_accent } else { p.on_window };
            let content = row![icon(glyph, 16, fg), text(label).size(13).color(c(fg))].spacing(6).align_y(iced::Center);
            button(content)
                .padding([8, 14])
                .on_press_maybe(busy.is_none().then_some(message))
                .style(move |_, s| {
                    if primary {
                        pill(p.accent, p.on_accent, s)
                    } else {
                        pill(p.container_high, p.on_window, s)
                    }
                })
        };
        let header = row![
            text(t!("Collections")).size(20),
            space().width(Fill),
            action(t!("New"), icons::ADD, Message::New, false),
            (library.collections.list.len() >= 2).then(|| action(t!("Compare…"), icons::LIST, Message::Compare, false)),
            action(t!("Import"), icons::FOLDER, Message::Import, false),
            action(t!("Export"), icons::LINK, Message::Export, false),
            action(t!("Multiplayer"), icons::SWAP, Message::Multiplayer, false),
        ]
        .spacing(8)
        .align_y(iced::Center);

        let active = library.collections.active.clone();
        let installed: std::collections::HashSet<&str> = library.state.mods.iter().map(|m| m.id.as_str()).collect();
        let collection = library.collections.active();
        let missing = collection.mods.iter().filter(|id| !installed.contains(id.as_str())).count();
        let detail = if missing == 0 {
            tnf!("{count} mod", "{count} mods", count = collection.mods.len())
        } else {
            tnf!(
                "{count} mod, {missing} not installed",
                "{count} mods, {missing} not installed",
                count = collection.mods.len(),
                missing = missing
            )
        };
        let frozen = collection.frozen.len();
        let patch_name = library
            .patch
            .as_ref()
            .filter(|patch| !patch.merges().is_empty() || !patch.files().is_empty())
            .map(|patch| patch.target().name.clone());
        let mut facts = row![chip(detail, p.muted)].spacing(6);
        if let Some(name) = &patch_name {
            facts = facts.push(chip(name.clone(), p.accent));
        }
        if frozen > 0 {
            facts = facts.push(chip(tnf!("{count} frozen", "{count} frozen", count = frozen), p.warning));
        }
        let mut actions = row![
            action(t!("Rename"), icons::SWAP, Message::Rename, false),
            action(t!("Duplicate"), icons::ADD, Message::Duplicate, false),
            action(t!("Delete"), icons::WARNING, Message::Delete, false),
            space().width(Fill),
            action(t!("Merge into One Mod"), icons::PATCH, Message::Merge, false),
        ]
        .spacing(8)
        .align_y(iced::Center);
        if collection.patch.is_some() && (collection.patch_dir.is_some() || library.settings.game.extra_mod_dir.is_some()) {
            let label = if collection.patch_dir.is_some() {
                t!("Move Patch to the Mod Folder")
            } else {
                t!("Move Patch to the Extra Mod Folder")
            };
            actions = actions.push(action(label, icons::FOLDER, Message::MovePatch, false));
        }
        actions = if frozen > 0 {
            actions.push(action(t!("Unfreeze"), icons::REFRESH, Message::Unfreeze, false))
        } else {
            actions.push(action(t!("Freeze"), icons::HIDE, Message::Freeze, false))
        };
        let updated: Element<'a, Message> = if self.frozen_updates.is_empty() {
            space().height(0).into()
        } else {
            row![
                icon(icons::WARNING, 16, p.warning),
                text(tnf!(
                    "{count} frozen mod updated on the Workshop",
                    "{count} frozen mods updated on the Workshop",
                    count = self.frozen_updates.len()
                ))
                .size(13)
                .width(Fill),
                button(text(t!("Show")).size(12).color(c(p.accent)))
                    .padding([4, 10])
                    .on_press(Message::ShowFrozenUpdates)
                    .style(move |_, s| ghost(p.accent, s)),
            ]
            .spacing(8)
            .align_y(iced::Center)
            .into()
        };
        let active_card = container(
            column![
                row![
                    text(active.clone()).font(DISPLAY).size(26),
                    space().width(Fill),
                    filled_chip(t!("Playing"), p.accent, p.on_accent)
                ]
                .align_y(iced::Center)
                .spacing(8),
                facts,
                updated,
                actions,
            ]
            .spacing(12),
        )
        .padding(20)
        .width(Fill)
        .style(move |_| {
            let mut style = surface(p.container, p.on_window, 28.0);
            style.border = iced::Border {
                radius: 28.0.into(),
                width: 2.0,
                color: c(p.accent),
            };
            style
        });

        let missing_list: Element<'a, Message> = not_installed(library, p).unwrap_or_else(|| space().height(0).into());

        let others: Vec<&drukhal_core::mods::collections::Collection> = library.collections.list.iter().filter(|coll| coll.name != active).collect();
        let cards: Element<'a, Message> = if others.is_empty() {
            text(t!("No other collections yet. Make one with New, or Duplicate this one."))
                .size(12)
                .color(c(p.muted))
                .into()
        } else {
            column(others.into_iter().map(|coll| {
                let missing = coll.mods.iter().filter(|id| !installed.contains(id.as_str())).count();
                let detail = if missing == 0 {
                    tnf!("{count} mod", "{count} mods", count = coll.mods.len())
                } else {
                    tnf!(
                        "{count} mods, {missing} not installed",
                        "{count} mods, {missing} not installed",
                        count = coll.mods.len(),
                        missing = missing
                    )
                };
                let badge: Element<'a, Message> = if !coll.frozen.is_empty() {
                    chip(t!("frozen"), p.warning)
                } else {
                    space().into()
                };
                button(
                    column![
                        row![text(coll.name.as_str()).size(17), space().width(Fill), badge]
                            .align_y(iced::Center)
                            .spacing(8),
                        text(detail).size(12).color(c(p.muted))
                    ]
                    .spacing(4),
                )
                .padding(16)
                .width(Fill)
                .on_press_maybe(busy.is_none().then(|| Message::Switch(coll.name.clone())))
                .style(move |_, s| {
                    let mut style = pill(p.container, p.on_window, s);
                    style.border.radius = 28.0.into();
                    style
                })
                .into()
            }))
            .spacing(8)
            .into()
        };

        let note: Element<'a, Message> = match busy {
            Some(what) => {
                let content: Element<'a, Message> = if let Some((done, total)) = self.merge_progress {
                    let count = if total == 0 {
                        t!("Preparing…")
                    } else {
                        tf!("{done} / {total}", done = done, total = total)
                    };
                    column![
                        row![
                            text(tf!("{what}", what = what)).size(12).color(c(p.warning)),
                            space().width(Fill),
                            text(count).size(12).color(c(p.muted)),
                        ]
                        .align_y(iced::Center),
                        progress_bar(0.0..=total.max(1) as f32, done.min(total.max(1)) as f32).girth(6),
                    ]
                    .spacing(6)
                    .into()
                } else {
                    row![text(tf!("{what}", what = what)).size(12).color(c(p.warning))].into()
                };
                container(content).padding([8, 12]).width(Fill).style(move |_| outlined(p.warning, 20.0)).into()
            }
            None => text(t!(
                "A collection is a load order you can switch to. Switching saves the current one first, and sets the Paradox Launcher's playset too."
            ))
            .size(12)
            .color(c(p.muted))
            .into(),
        };

        container(
            column![header, note, active_card, missing_list, scrollable(cards).height(Fill),]
                .spacing(12)
                .max_width(900),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| surface(p.container_low, p.on_window, 28.0))
        .into()
    }
}

/// The active collection's mods that aren't installed: where each would
/// load, a link to get it, and a button to drop it from the collection.
/// `None` when nothing is missing. Shared by the load order and this page.
pub fn not_installed<'a>(library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
    let placeholders = library.collections.active().placeholders(&library.state.mods);
    if placeholders.is_empty() {
        return None;
    }
    let steam_ids: Vec<u64> = placeholders.iter().filter_map(|ph| ph.steam_id).collect();
    let mut head = row![text(t!("Not Installed")).size(11).color(c(p.accent)), space().width(Fill)].align_y(iced::Center);
    if !steam_ids.is_empty() {
        let tip = tnf!(
            "Open {count} Workshop page in browser",
            "Open {count} Workshop pages in browser",
            count = steam_ids.len()
        );
        head = head.push(tooltip(
            button(text(t!("Open All in Browser")).size(11).color(c(p.accent)))
                .padding([2, 8])
                .on_press(Message::OpenPages(steam_ids))
                .style(move |_, s| ghost(p.accent, s)),
            container(text(tip).size(12))
                .padding([6, 10])
                .style(move |_| surface(p.container_high, p.on_window, 20.0)),
            tooltip::Position::Top,
        ));
    }
    let mut list = column![head].spacing(4);
    for ph in placeholders {
        let after = match &ph.after {
            Some(after) => tf!("Loads after {name} once it's installed", name = after),
            None => t!("Loads first once it's installed"),
        };
        let mut line = row![
            tooltip(
                icon(icons::WARNING, 14, p.warning),
                container(text(t!("Not installed, so it's left out of the game's load order")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 20.0)),
                tooltip::Position::Top
            ),
            column![text(ph.name).size(13), text(after).size(11).color(c(p.muted))].spacing(2).width(Fill),
        ]
        .spacing(8)
        .align_y(iced::Center);
        if let Some(id) = ph.steam_id {
            line = line.push(tooltip(
                button(icon(icons::LINK, 14, p.accent))
                    .padding([4, 8])
                    .on_press(Message::OpenPage(id))
                    .style(move |_, s| ghost(p.accent, s)),
                container(text(t!("Open on the Steam Workshop to subscribe")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 20.0)),
                tooltip::Position::Top,
            ));
        }
        line = line.push(
            button(text(t!("Remove")).size(11))
                .padding([4, 10])
                .on_press(Message::Forget(ph.id))
                .style(move |_, s| ghost(p.muted, s)),
        );
        list = list.push(
            container(line)
                .padding([6, 14])
                .width(Fill)
                .style(move |_| surface(p.container, p.on_window, 20.0)),
        );
    }
    Some(list.into())
}

fn dialog_sheet<'a>(p: &'a Palette, title: String, body: Element<'a, Message>, actions: Element<'a, Message>) -> Element<'a, Message> {
    let card = container(
        column![
            text(title).size(21),
            scrollable(container(body).max_height(420.0)).height(Length::Shrink),
            actions
        ]
        .spacing(16),
    )
    .padding(24)
    .width(640)
    .max_height(660)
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
    .on_press(Message::Close);
    stack![scrim, container(opaque(card)).center(Fill)].into()
}

fn comparison_view<'a>(comp: &'a Comparison, theirs: &'a str, p: &'a Palette) -> Element<'a, Message> {
    let group = |title: String, description: String, rows: Vec<Element<'a, Message>>| -> Element<'a, Message> {
        let body = column(rows).spacing(4);
        container(column![text(title).size(15), text(description).size(12).color(c(p.muted)), body].spacing(8))
            .padding([14, 20])
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 28.0))
            .into()
    };
    let row_for = |title: String, detail: String, warning: bool| -> Element<'a, Message> {
        let mut line = row![text(title).size(13).width(Fill), text(detail).size(12).color(c(p.muted))]
            .spacing(10)
            .align_y(iced::Center);
        if warning {
            line = line.push(icon(icons::WARNING, 14, p.error));
        }
        line.into()
    };
    if comp.matches() {
        return group(
            tf!("Compared With {name}", name = theirs),
            t!("Same game version, mods, load order and mod files"),
            vec![
                container(
                    row![icon(icons::OK, 18, p.success), text(t!("Everything matches")).size(14)]
                        .spacing(10)
                        .align_y(iced::Center),
                )
                .padding(8)
                .into(),
            ],
        );
    }
    let mut sections = Vec::new();
    if comp.game_version.is_some() || comp.builds.is_some() || !comp.game_files.is_empty() {
        let mut rows = Vec::new();
        if let Some((mine, theirs)) = &comp.game_version {
            rows.push(row_for(
                t!("Different game version"),
                tf!("Yours: {mine} · Theirs: {theirs}", mine = mine, theirs = theirs),
                false,
            ));
        }
        if let Some((mine, theirs)) = comp.builds {
            rows.push(row_for(
                t!("Different game build"),
                tf!("Yours: {mine} · Theirs: {theirs}", mine = mine.describe(), theirs = theirs.describe()),
                true,
            ));
        }
        for f in comp.game_files.iter().take(ROWS) {
            rows.push(file_row(f, p));
        }
        if comp.game_files.len() > ROWS {
            rows.push(
                text(tf!("…and {count} more", count = comp.game_files.len() - ROWS))
                    .size(12)
                    .color(c(p.muted))
                    .into(),
            );
        }
        sections.push(group(t!("Game"), t!("The base game's files differ."), rows));
    }
    if !comp.only_mine.is_empty() {
        sections.push(group(
            t!("Only You Have"),
            t!("Enabled for you but not for them"),
            comp.only_mine.iter().take(ROWS).map(|m| row_for(m.clone(), String::new(), false)).collect(),
        ));
    }
    if !comp.only_theirs.is_empty() {
        sections.push(group(
            t!("Only They Have"),
            t!("Enabled for them but not for you"),
            comp.only_theirs.iter().take(ROWS).map(|m| row_for(m.clone(), String::new(), false)).collect(),
        ));
    }
    if !comp.order.is_empty() {
        let rows = comp
            .order
            .iter()
            .filter(|(_, a, b)| a != b)
            .take(ROWS)
            .map(|(name, mine, theirs)| row_for(name.clone(), tf!("Yours: {mine} · Theirs: {theirs}", mine = mine, theirs = theirs), false))
            .collect();
        sections.push(group(
            t!("Different Load Order"),
            t!("The mods you both have load in a different order, which changes which files win"),
            rows,
        ));
    }
    for m in comp.mods.iter().take(ROWS) {
        let rows = m.files.iter().take(ROWS).map(|f| file_row(f, p)).collect();
        sections.push(group(
            m.name.clone(),
            tnf!("{count} file differs", "{count} files differ", count = m.files.len()),
            rows,
        ));
    }
    if !comp.case.is_empty() {
        let rows = comp
            .case
            .iter()
            .take(ROWS)
            .map(|(name, files)| row_for(name.clone(), tnf!("{count} file", "{count} files", count = files.len()), true))
            .collect();
        sections.push(group(
            t!("Files the Linux Build May Skip"),
            t!("The native Linux build reads file and folder names exactly, unlike Windows, so it may skip these files. Its checksum then doesn't match; whoever runs it can switch to the Windows build through Proton."),
            rows,
        ));
    }
    container(column(sections).spacing(8)).into()
}

fn file_row<'a>(f: &'a FileDiff, p: &'a Palette) -> Element<'a, Message> {
    let what = match f {
        FileDiff::Changed(_) => t!("Different"),
        FileDiff::LineEndings(_) => t!("Only line endings differ"),
        FileDiff::OnlyMine(_) => t!("Only in yours"),
        FileDiff::OnlyTheirs(_) => t!("Only in theirs"),
    };
    let checksum = multiplayer::in_checksum(f.path());
    row![
        text(f.path()).font(MONO).size(11).width(Fill),
        text(what).size(12).color(c(p.muted)),
        if checksum { chip(t!("checksum"), p.error) } else { space().into() },
    ]
    .spacing(8)
    .align_y(iced::Center)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_exported_files_safely() {
        assert_eq!(safe_file_name("My: Game?"), "My_ Game_");
        assert_eq!(safe_file_name("  ...  "), "collection");
        assert_eq!(safe_file_name("Main Campaign"), "Main Campaign");
    }

    #[test]
    fn names_export_files_by_format() {
        assert_eq!(export_file_name("Main Campaign", ExportFormat::Drukhal), "Main Campaign.json");
        assert_eq!(export_file_name("Main Campaign", ExportFormat::Bundle), "Main Campaign.zip");
        assert_eq!(export_file_name("Main Campaign", ExportFormat::Irony), "Main Campaign (Irony).zip");
        assert_eq!(export_file_name("Main Campaign", ExportFormat::Launcher), "Main Campaign.json");
        assert_eq!(export_file_name("My: Game?", ExportFormat::Irony), "My_ Game_ (Irony).zip");
        assert_eq!(export_file_name("  ...  ", ExportFormat::Irony), "collection (Irony).zip");
        assert_eq!(export_file_name("Main Campaign (Irony)", ExportFormat::Irony), "Main Campaign (Irony).zip");
        assert_eq!(export_file_name("Main Campaign (irony)", ExportFormat::Irony), "Main Campaign (Irony).zip");
        assert_eq!(export_file_name("Étoile (Irony)", ExportFormat::Irony), "_toile (Irony).zip");
        assert_eq!(export_file_name("Étoile", ExportFormat::Irony), "_toile (Irony).zip");
    }

    #[test]
    fn sizes_for_people() {
        assert_eq!(human_size(999), "999 bytes");
        assert_eq!(human_size(1_500), "1.5 kB");
        assert_eq!(human_size(2_500_000), "2.5 MB");
    }
}
