//! Housekeeping in the iced app: repairing descriptors, finding mods whose
//! files another mod replaces completely, the merged patch's backups, DLC
//! switches, reloading the mods, and the Workshop requirements of the
//! enabled mods. Everything that changes the load order goes through
//! `Library`, so the Mods view sees it at once.

use std::collections::{BTreeSet, HashMap};

use drukhal_core::merge::snapshot::{self, Snapshot};
use drukhal_core::merge::{order_check, scan, unused};
use drukhal_core::mods::checks;
use drukhal_core::mods::load_order::{self, DlcLoad};
use drukhal_core::mods::repair;
use drukhal_core::mods::requirements::Cache;
use drukhal_core::paradox::dlc::{self, Dlc};
use drukhal_core::paradox::workshop;
use drukhal_core::secrets;
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, text_input, toggler};
use iced::{Background, Color, Element, Fill, Shadow, Task, Vector};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, c, chip, field, ghost, icon, icons, outlined, pill, surface};

/// The most names a card lists before summarising the rest.
const NAMED: usize = 4;

/// A mod whose every file later mods replace.
#[derive(Debug, Clone)]
pub struct UnusedRow {
    id: String,
    name: String,
    shipped: usize,
    /// Replacers' names, most files first.
    by: Vec<(String, usize)>,
}

/// What Steam said each Workshop item requires, by item.
type Fetched = HashMap<u64, Vec<(u64, String)>>;

/// One Workshop item a mod needs.
#[derive(Debug, Clone)]
struct Needed {
    steam_id: u64,
    name: String,
    /// The installed mod, if there is one; whether it's on.
    installed: Option<(usize, bool)>,
}

/// A mod and what its Workshop page says it needs.
#[derive(Debug, Clone)]
struct RequirementRow {
    id: String,
    name: String,
    needed: Vec<Needed>,
}

enum Sheet {
    Repair(repair::Findings),
    Unused {
        rows: Vec<UnusedRow>,
        scanning: bool,
        error: Option<String>,
    },
    Backups(Vec<Snapshot>),
    Dlcs {
        dlcs: Vec<Dlc>,
        disabled: BTreeSet<String>,
        error: Option<String>,
    },
    Requirements {
        rows: Vec<RequirementRow>,
        cache: Cache,
        key: String,
        fetching: bool,
        error: Option<String>,
    },
}

pub struct State {
    sheet: Option<Sheet>,
    /// How many descriptors could be repaired, for the panel.
    findings: usize,
    busy: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Message {
    OpenRepair,
    OpenUnused,
    OpenBackups,
    OpenDlcs,
    OpenRequirements,
    Close,
    RepairFix,
    RepairAll,
    UnusedScanned(Box<Result<Vec<UnusedRow>, String>>),
    DisableUnused(String),
    DisableAllUnused,
    BackupNow,
    Restore(usize),
    ToggleDlc(String, bool),
    AllDlcsOn,
    SaveDlcs,
    ReloadMods,
    RequirementKey(String),
    FetchRequirements,
    RequirementsFetched(Box<Result<Fetched, String>>),
    EnableRequirement(usize),
    OpenRequirement(u64),
    IgnoreRequirement(String, u64),
}

/// What happened, for the app's status line.
pub type Notice = Option<(String, bool)>;

impl State {
    pub fn new(library: &Library) -> Self {
        Self {
            sheet: None,
            findings: repair_count(library),
            busy: None,
        }
    }

    pub fn escape(&mut self) -> bool {
        let open = self.sheet.is_some();
        self.sheet = None;
        open
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Notice) {
        let mut notice: Notice = None;
        let mut task = Task::none();
        match message {
            Message::OpenRepair => {
                let findings = repair::find(&library.user_dir, &library.state.mods);
                self.findings = findings.stale.len() + findings.orphans.len();
                if self.findings == 0 {
                    notice = Some((t!("No descriptors need repair"), false));
                } else {
                    self.sheet = Some(Sheet::Repair(findings));
                }
            }
            Message::OpenUnused => {
                self.sheet = Some(Sheet::Unused {
                    rows: Vec::new(),
                    scanning: true,
                    error: None,
                });
                let mods = library.state.mods.clone();
                let enabled = library.state.enabled.clone();
                let revision = library.state.revision;
                let languages = library.settings.game.languages(&library.user_dir);
                let game_dir = library.game_dir();
                let version = library.game_version().map(str::to_owned);
                self.busy = Some(t!("Looking for mods that change nothing…"));
                task = Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            let analysis = scan::run(&mods, &enabled, revision, &languages, game_dir.as_deref(), version.as_deref());
                            let order = order_check::relations(&analysis.report, &analysis.roots, &analysis.depends_on);
                            let found = unused::unused(&analysis.report, &analysis.depends_on, &order);
                            found
                                .iter()
                                .filter_map(|u| {
                                    Some(UnusedRow {
                                        id: analysis.ids.get(u.mod_position)?.clone(),
                                        name: analysis.names.get(u.mod_position)?.clone(),
                                        shipped: analysis.report.shipped.get(u.mod_position).copied().unwrap_or(0),
                                        by: u.by.iter().filter_map(|&(m, n)| Some((analysis.names.get(m)?.clone(), n))).collect(),
                                    })
                                })
                                .collect::<Vec<_>>()
                        })
                        .await
                    },
                    |result| {
                        Message::UnusedScanned(Box::new(match result {
                            Ok(rows) => Ok(rows),
                            Err(_) => Err(t!("The scan failed")),
                        }))
                    },
                );
            }
            Message::OpenBackups => {
                let target = library.patch_target();
                let list = snapshot::list(&library.backup_dir, &target);
                self.sheet = Some(Sheet::Backups(list));
            }
            Message::OpenDlcs => {
                let Some(game) = &library.game else {
                    notice = Some((t!("Stellaris wasn't found, so its DLCs can't be listed"), true));
                    return (task, notice);
                };
                let dlcs = dlc::installed(&game.dir);
                if dlcs.is_empty() {
                    notice = Some((t!("No DLCs are installed"), true));
                    return (task, notice);
                }
                let disabled = match DlcLoad::read(&library.user_dir) {
                    Ok(load) => load.disabled_dlcs.into_iter().collect(),
                    Err(e) => {
                        notice = Some((tf!("Could not read the DLC settings: {error}", error = e), true));
                        return (task, notice);
                    }
                };
                self.sheet = Some(Sheet::Dlcs { dlcs, disabled, error: None });
            }
            Message::OpenRequirements => {
                let cache = Cache::load(&Cache::path());
                let rows = requirement_rows(library);
                let key = library.settings.steam_key.clone();
                self.sheet = Some(Sheet::Requirements {
                    rows,
                    cache,
                    key,
                    fetching: false,
                    error: None,
                });
            }
            Message::Close => self.sheet = None,
            Message::RepairFix => {
                notice = repair_now(library, false);
                self.findings = repair_count(library);
                self.sheet = None;
            }
            Message::RepairAll => {
                notice = repair_now(library, true);
                self.findings = repair_count(library);
                self.sheet = None;
            }
            Message::UnusedScanned(result) => {
                self.busy = None;
                match *result {
                    Ok(rows) => {
                        if let Some(Sheet::Unused { rows: field, scanning, error }) = &mut self.sheet {
                            *field = rows;
                            *scanning = false;
                            *error = None;
                        }
                    }
                    Err(e) => {
                        if let Some(Sheet::Unused { scanning, error, .. }) = &mut self.sheet {
                            *scanning = false;
                            *error = Some(e);
                        }
                    }
                }
            }
            Message::DisableUnused(id) => {
                if let Some(i) = library.state.mods.iter().position(|m| m.id == id) {
                    library.state.set_enabled(i, false);
                    library.recheck();
                    if let Some(Sheet::Unused { rows, .. }) = &mut self.sheet {
                        rows.retain(|r| r.id != id);
                    }
                    notice = Some((t!("Turned off a mod that changes nothing"), false));
                }
            }
            Message::DisableAllUnused => {
                if let Some(Sheet::Unused { rows, .. }) = &self.sheet {
                    let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
                    let indices: Vec<usize> = ids.iter().filter_map(|id| library.state.mods.iter().position(|m| &m.id == id)).collect();
                    if !indices.is_empty() && library.state.set_enabled_many(&indices, false) {
                        library.recheck();
                        notice = Some((tnf!("Turned off {count} mod", "Turned off {count} mods", count = indices.len()), false));
                        self.sheet = None;
                    }
                }
            }
            Message::BackupNow => {
                let target = library.patch_target();
                let (user_dir, backup_dir) = (library.user_dir.clone(), library.backup_dir.clone());
                match snapshot::take(&user_dir, &target, &backup_dir, &t!("Backed up by hand")) {
                    Ok(Some(_)) => {
                        let list = snapshot::list(&backup_dir, &target);
                        self.sheet = Some(Sheet::Backups(list));
                        notice = Some((t!("Backed up the merged patch"), false));
                    }
                    Ok(None) => notice = Some((t!("This collection has no merged patch yet"), true)),
                    Err(e) => notice = Some((tf!("Could not back up the merged patch: {error}", error = e), true)),
                }
            }
            Message::Restore(at) => {
                let snapshot = match &self.sheet {
                    Some(Sheet::Backups(list)) => list.get(at).cloned(),
                    _ => None,
                };
                if let Some(snapshot) = snapshot {
                    // Dropped first: it would otherwise write its old records back.
                    library.patch = None;
                    let target = library.patch_target();
                    match snapshot::restore(&library.user_dir, &target, &library.backup_dir, &snapshot) {
                        Ok(()) => {
                            library.open_patch();
                            let list = snapshot::list(&library.backup_dir, &target);
                            self.sheet = Some(Sheet::Backups(list));
                            notice = Some((tf!("Restored the merged patch from {when}", when = when(&snapshot)), false));
                        }
                        Err(e) => notice = Some((tf!("Could not restore the backup: {error}", error = e), true)),
                    }
                }
            }
            Message::ToggleDlc(id, on) => {
                if let Some(Sheet::Dlcs { disabled, .. }) = &mut self.sheet {
                    if on {
                        disabled.remove(&id);
                    } else {
                        disabled.insert(id);
                    }
                }
            }
            Message::AllDlcsOn => {
                if let Some(Sheet::Dlcs { disabled, .. }) = &mut self.sheet {
                    disabled.clear();
                }
            }
            Message::SaveDlcs => {
                if let Some(Sheet::Dlcs { disabled, error, .. }) = &mut self.sheet {
                    let list: Vec<String> = disabled.iter().cloned().collect();
                    match load_order::save_disabled_dlcs(&library.user_dir, &library.backup_dir, &list) {
                        Ok(_) if list.is_empty() => {
                            notice = Some((t!("Every DLC is on"), false));
                            self.sheet = None;
                        }
                        Ok(_) => {
                            notice = Some((tnf!("{count} DLC is off", "{count} DLCs are off", count = list.len()), false));
                            self.sheet = None;
                        }
                        Err(e) => *error = Some(tf!("Could not save the DLC settings: {error}", error = e)),
                    }
                }
            }
            Message::ReloadMods => {
                self.busy = Some(t!("Reloading mods…"));
                notice = match library.reload_mods() {
                    Ok(summary) => {
                        self.findings = repair_count(library);
                        Some((summary, false))
                    }
                    Err(e) => Some((e, true)),
                };
                self.busy = None;
            }
            Message::RequirementKey(key) => {
                if let Some(Sheet::Requirements { key: field, .. }) = &mut self.sheet {
                    *field = key;
                }
            }
            Message::FetchRequirements => {
                let mut key = String::new();
                let mut ids = Vec::new();
                if let Some(Sheet::Requirements {
                    cache, key: field, fetching, ..
                }) = &mut self.sheet
                {
                    let enabled: Vec<drukhal_core::mods::Mod> = library.state.enabled.iter().filter_map(|&i| library.state.mods.get(i).cloned()).collect();
                    ids = cache.stale(&enabled);
                    key = field.trim().to_owned();
                    *fetching = !ids.is_empty();
                }
                if ids.is_empty() {
                    notice = Some((t!("The requirements of every enabled Workshop mod are known"), false));
                } else {
                    // A key typed here goes to the keyring, or else the
                    // private settings file, as the AI key does.
                    let stored = if key.is_empty() {
                        secrets::get(secrets::STEAM)
                            .ok()
                            .flatten()
                            .or_else(|| (!library.settings.steam_key.is_empty()).then(|| library.settings.steam_key.clone()))
                            .unwrap_or_default()
                    } else {
                        if secrets::set(secrets::STEAM, &key).is_ok() {
                            library.settings.steam_key.clear();
                        } else {
                            library.settings.steam_key = key.clone();
                        }
                        if let Err(e) = library.save_settings() {
                            notice = Some((e, true));
                        }
                        key
                    };
                    if stored.trim().is_empty() {
                        if let Some(Sheet::Requirements { fetching, error, .. }) = &mut self.sheet {
                            *fetching = false;
                            *error = Some(t!("Set a Steam Web API key to read the Workshop requirements"));
                        }
                    } else {
                        self.busy = Some(t!("Reading requirements from Steam…"));
                        task = Task::perform(
                            async move { tokio::task::spawn_blocking(move || workshop::requirements(&stored, &ids)).await },
                            |result| {
                                Message::RequirementsFetched(Box::new(match result {
                                    Ok(result) => result,
                                    Err(_) => Err(t!("The fetch failed")),
                                }))
                            },
                        );
                    }
                }
            }
            Message::RequirementsFetched(result) => {
                self.busy = None;
                match *result {
                    Ok(found) => {
                        let mut key = String::new();
                        if let Some(Sheet::Requirements { cache, key: field, .. }) = &mut self.sheet {
                            cache.update(found);
                            if let Err(e) = cache.save(&Cache::path()) {
                                drukhal_core::diagnostics::log!("requirements", "Could not save the Workshop requirements: {e}");
                            }
                            cache.apply(&mut library.state.mods, &library.settings.ignored_requirements);
                            key = field.clone();
                        }
                        library.recheck();
                        let rows = requirement_rows(library);
                        self.sheet = Some(Sheet::Requirements {
                            rows,
                            cache: Cache::load(&Cache::path()),
                            key,
                            fetching: false,
                            error: None,
                        });
                        notice = Some((t!("Workshop requirements updated"), false));
                    }
                    Err(e) => {
                        if let Some(Sheet::Requirements { fetching, error, .. }) = &mut self.sheet {
                            *fetching = false;
                            *error = Some(e);
                        }
                    }
                }
            }
            Message::EnableRequirement(i) => {
                let mut order = library.state.enabled.clone();
                order.extend([i]);
                let sorted = checks::sort_by_dependencies(&library.state.mods, &order);
                library.state.reorder(sorted);
                library.recheck();
                let rows = requirement_rows(library);
                if let Some(Sheet::Requirements { rows: field, .. }) = &mut self.sheet {
                    *field = rows;
                }
                notice = Some((t!("Enabled the mod it requires"), false));
            }
            Message::OpenRequirement(id) => {
                let url = workshop::page_url(id);
                notice = match drukhal_core::platform::open(&url) {
                    Ok(()) => Some((tf!("Opened {url} in your browser", url = url), false)),
                    Err(e) => Some((tf!("Could not open the Workshop page: {error}", error = e), true)),
                };
            }
            Message::IgnoreRequirement(mod_id, steam_id) => {
                library.settings.ignored_requirements.insert(steam_id);
                let saved = library.save_settings();
                if let Some(m) = library.state.mods.iter_mut().find(|m| m.id == mod_id) {
                    m.requires.retain(|r| r.steam_id != steam_id);
                }
                library.recheck();
                let rows = requirement_rows(library);
                if let Some(Sheet::Requirements { rows: field, .. }) = &mut self.sheet {
                    *field = rows;
                }
                notice = Some(match saved {
                    Ok(()) => (t!("No longer treated as required"), false),
                    Err(e) => (e, true),
                });
            }
        }
        (task, notice)
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        self.panel(library, p)
    }

    pub fn overlay<'a>(&'a self, _library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.sheet.as_ref()?;
        let (title, body, actions): (String, Element<'a, Message>, Element<'a, Message>) = match sheet {
            Sheet::Repair(findings) => {
                let mut list = column![].spacing(6);
                for stale in &findings.stale {
                    list = list.push(
                        row![
                            icon(icons::WARNING, 16, p.warning),
                            column![
                                text(stale.id.as_str()).size(13),
                                text(tf!("points at {old}, but it's at {new}", old = &stale.old, new = stale.new.display()))
                                    .size(11)
                                    .color(c(p.muted))
                            ]
                            .spacing(2)
                            .width(Fill),
                        ]
                        .spacing(10)
                        .align_y(iced::Center),
                    );
                }
                for orphan in &findings.orphans {
                    list = list.push(
                        row![
                            icon(icons::TRASH, 16, p.error),
                            column![
                                text(orphan.name.as_str()).size(13),
                                text(orphan.id.as_str()).font(MONO).size(11).color(c(p.muted))
                            ]
                            .spacing(2)
                            .width(Fill),
                        ]
                        .spacing(10)
                        .align_y(iced::Center),
                    );
                }
                if findings.is_empty() {
                    list = list.push(text(t!("Every descriptor points where its mod is.")).size(13).color(c(p.muted)));
                } else {
                    list = list.push(text(t!("Changed or removed descriptors are backed up first.")).size(12).color(c(p.muted)));
                }
                let mut actions = row![
                    space().width(Fill),
                    button(text(t!("Cancel")).size(14))
                        .padding([10, 18])
                        .on_press(Message::Close)
                        .style(move |_, s| ghost(p.on_window, s)),
                ]
                .spacing(8);
                if !findings.stale.is_empty() {
                    let label = if findings.orphans.is_empty() { t!("Fix paths") } else { t!("Fix paths only") };
                    actions = actions.push(
                        button(text(label).size(14))
                            .padding([10, 18])
                            .on_press(Message::RepairFix)
                            .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    );
                }
                if !findings.orphans.is_empty() {
                    let label = if findings.stale.is_empty() { t!("Remove") } else { t!("Fix and remove") };
                    actions = actions.push(
                        button(text(label).size(14).color(c(p.on_accent)))
                            .padding([10, 18])
                            .on_press(Message::RepairAll)
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    );
                }
                (t!("Repair Mod Descriptors?"), list.into(), actions.into())
            }
            Sheet::Unused { rows, scanning, error } => {
                let mut list = column![].spacing(6);
                if *scanning {
                    list = list.push(text(t!("Scanning the load order…")).size(13).color(c(p.muted)));
                }
                if let Some(error) = error {
                    list = list.push(text(error.as_str()).size(13).color(c(p.error)));
                }
                for row in rows {
                    let by: Vec<&str> = row.by.iter().take(NAMED).map(|(name, _)| name.as_str()).collect();
                    let more = row.by.len().saturating_sub(NAMED);
                    let replacers = if more == 0 {
                        by.join(", ")
                    } else {
                        tnf!("{mods} and {count} more", "{mods} and {count} more", count = more, mods = by.join(", "))
                    };
                    let detail = tf!("Every file it ships ({count}) is replaced by {mods}", count = row.shipped, mods = replacers);
                    list = list.push(
                        container(
                            row![
                                column![text(row.name.as_str()).size(14), text(detail).size(11).color(c(p.muted))]
                                    .spacing(2)
                                    .width(Fill),
                                button(text(t!("Disable")).size(12))
                                    .padding([6, 12])
                                    .on_press(Message::DisableUnused(row.id.clone()))
                                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                            ]
                            .spacing(10)
                            .align_y(iced::Center),
                        )
                        .padding([8, 10])
                        .width(Fill)
                        .style(move |_| surface(p.container, p.on_window, 20.0)),
                    );
                }
                if rows.is_empty() && !*scanning && error.is_none() {
                    list = list.push(text(t!("Every enabled mod changes something the game uses.")).size(13).color(c(p.muted)));
                }
                let actions = row![
                    space().width(Fill),
                    button(text(t!("Disable all")).size(14))
                        .padding([10, 18])
                        .on_press_maybe((!rows.is_empty()).then_some(Message::DisableAllUnused))
                        .style(move |_, s| pill(p.error, p.on_accent, s)),
                    button(text(t!("Close")).size(14))
                        .padding([10, 18])
                        .on_press(Message::Close)
                        .style(move |_, s| ghost(p.on_window, s)),
                ]
                .spacing(8);
                (t!("Mods That Change Nothing"), list.into(), actions.into())
            }
            Sheet::Backups(list) => {
                let mut rows = column![].spacing(6);
                if list.is_empty() {
                    rows = rows.push(
                        text(t!(
                            "No backups yet. The merged patch is backed up before each Merge All or Update All, and before merges are removed from it."
                        ))
                        .size(13)
                        .color(c(p.muted)),
                    );
                }
                for (i, snapshot) in list.iter().enumerate() {
                    rows = rows.push(
                        container(
                            row![
                                column![
                                    text(snapshot.reason.as_str()).size(13),
                                    text(tf!("{when} · {contents}", when = when(snapshot), contents = contents(snapshot)))
                                        .size(11)
                                        .color(c(p.muted))
                                ]
                                .spacing(2)
                                .width(Fill),
                                button(text(t!("Restore…")).size(12))
                                    .padding([6, 12])
                                    .on_press(Message::Restore(i))
                                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                            ]
                            .spacing(10)
                            .align_y(iced::Center),
                        )
                        .padding([8, 10])
                        .width(Fill)
                        .style(move |_| surface(p.container, p.on_window, 20.0)),
                    );
                }
                let actions = row![
                    space().width(Fill),
                    button(text(t!("Back up now")).size(14))
                        .padding([10, 18])
                        .on_press(Message::BackupNow)
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    button(text(t!("Close")).size(14))
                        .padding([10, 18])
                        .on_press(Message::Close)
                        .style(move |_, s| ghost(p.on_window, s)),
                ]
                .spacing(8);
                (t!("Merged Patch Backups"), rows.into(), actions.into())
            }
            Sheet::Dlcs { dlcs, disabled, error } => {
                let mut rows = column![].spacing(4);
                rows = rows.push(text(t!("DLCs that are off aren't loaded by the game. In multiplayer, every player needs the same DLCs on, except content packs such as portraits and music.")).size(12).color(c(p.muted)));
                for d in dlcs {
                    let on = !disabled.contains(&d.id);
                    rows = rows.push(
                        container(
                            row![
                                column![text(d.name.as_str()).size(14), text(d.category.as_str()).size(11).color(c(p.muted))]
                                    .spacing(2)
                                    .width(Fill),
                                toggler(on)
                                    .on_toggle({
                                        let id = d.id.clone();
                                        move |on| Message::ToggleDlc(id.clone(), on)
                                    })
                                    .size(20),
                            ]
                            .spacing(10)
                            .align_y(iced::Center),
                        )
                        .padding([8, 10])
                        .width(Fill)
                        .style(move |_| {
                            if on {
                                surface(p.container, p.on_window, 20.0)
                            } else {
                                surface(p.container_low, p.muted, 20.0)
                            }
                        }),
                    );
                }
                if let Some(error) = error {
                    rows = rows.push(text(error.as_str()).size(12).color(c(p.error)));
                }
                let actions = row![
                    button(text(t!("Turn all on")).size(14))
                        .padding([10, 18])
                        .on_press(Message::AllDlcsOn)
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    space().width(Fill),
                    button(text(t!("Cancel")).size(14))
                        .padding([10, 18])
                        .on_press(Message::Close)
                        .style(move |_, s| ghost(p.on_window, s)),
                    button(text(t!("Save")).size(14).color(c(p.on_accent)))
                        .padding([10, 18])
                        .on_press(Message::SaveDlcs)
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8);
                (t!("DLC"), rows.into(), actions.into())
            }
            Sheet::Requirements {
                rows, key, fetching, error, ..
            } => {
                let mut content = column![].spacing(8);
                content = content.push(text(t!("What an enabled Workshop mod's page says it needs, from Steam. Requirements installed but off can be switched on; others open in your browser.")).size(12).color(c(p.muted)));
                if rows.is_empty() {
                    content = content.push(
                        text(t!("No enabled mod lists Workshop requirements, or they haven't been read yet."))
                            .size(13)
                            .color(c(p.muted)),
                    );
                }
                for row in rows {
                    let mut needed = column![].spacing(4);
                    for n in &row.needed {
                        let state_text = match n.installed {
                            Some((_, true)) => t!("on"),
                            Some((_, false)) => t!("installed but off"),
                            None => t!("not installed"),
                        };
                        let action: Element<'a, Message> = match n.installed {
                            Some((i, false)) => button(text(t!("Turn on")).size(11))
                                .padding([4, 10])
                                .on_press(Message::EnableRequirement(i))
                                .style(move |_, s| pill(p.container_high, p.on_window, s))
                                .into(),
                            Some((_, true)) => chip(state_text, p.success),
                            None => row![
                                chip(state_text, p.error),
                                button(text(t!("Workshop")).size(11))
                                    .padding([4, 10])
                                    .on_press(Message::OpenRequirement(n.steam_id))
                                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                                button(text(t!("Ignore")).size(11))
                                    .padding([4, 10])
                                    .on_press(Message::IgnoreRequirement(row.id.clone(), n.steam_id))
                                    .style(move |_, s| ghost(p.muted, s)),
                            ]
                            .spacing(4)
                            .into(),
                        };
                        needed = needed.push(row![text(n.name.as_str()).size(12).width(Fill), action].spacing(8).align_y(iced::Center));
                    }
                    content = content.push(
                        container(column![text(row.name.as_str()).size(14), needed].spacing(6))
                            .padding([10, 12])
                            .width(Fill)
                            .style(move |_| surface(p.container, p.on_window, 20.0)),
                    );
                }
                if let Some(error) = error {
                    content = content.push(text(error.as_str()).size(12).color(c(p.error)));
                }
                let placeholder = t!("Steam Web API key (only needed to read requirements)");
                content = content.push(
                    text_input(&placeholder, key)
                        .on_input(Message::RequirementKey)
                        .padding([8, 18])
                        .style(move |_, _| field(p, 999.0, false))
                        .secure(true),
                );
                if *fetching {
                    content = content.push(text(t!("Reading requirements from Steam…")).size(12).color(c(p.warning)));
                }
                let actions = row![
                    button(text(t!("Update from Steam")).size(14))
                        .padding([10, 18])
                        .on_press(Message::FetchRequirements)
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    space().width(Fill),
                    button(text(t!("Close")).size(14))
                        .padding([10, 18])
                        .on_press(Message::Close)
                        .style(move |_, s| ghost(p.on_window, s)),
                ]
                .spacing(8);
                (t!("Workshop Requirements"), content.into(), actions.into())
            }
        };
        Some(sheet_frame(p, title, body, actions))
    }

    fn panel<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let findings = self.findings;
        let repair_detail = if findings == 0 {
            t!("Every descriptor points where its mod is.")
        } else {
            tnf!("{count} descriptor needs a look", "{count} descriptors need a look", count = findings)
        };
        let cards = column![
            tool(
                p,
                t!("Repair descriptors"),
                repair_detail,
                icons::WARNING,
                vec![(t!("Repair…"), Message::OpenRepair, findings > 0)]
            ),
            tool(
                p,
                t!("Unused mods"),
                t!("Lists mods whose every file a later mod replaces, so turning them off changes nothing."),
                icons::HIDE,
                vec![(t!("Look for them…"), Message::OpenUnused, true)]
            ),
            tool(
                p,
                t!("Merged patch backups"),
                tf!(
                    "Each collection's patch keeps its last {count}. Restoring one is undoable.",
                    count = snapshot::KEPT
                ),
                icons::SAVE,
                vec![(t!("Show backups…"), Message::OpenBackups, true)]
            ),
            tool(
                p,
                t!("DLC"),
                t!("Turn expansions, story packs and species packs on or off, like Irony Mod Manager's DLC manager."),
                icons::GAMES,
                vec![(t!("Manage DLC…"), Message::OpenDlcs, library.game.is_some())]
            ),
            tool(
                p,
                t!("Workshop requirements"),
                t!("What the enabled mods' Workshop pages say they need, checked like descriptor dependencies."),
                icons::LINK,
                vec![(t!("Show requirements…"), Message::OpenRequirements, true)]
            ),
            tool(
                p,
                t!("Reload mods"),
                t!("Reads the mod folders and Steam's Workshop folders again, for mods subscribed to while the app was open."),
                icons::REFRESH,
                vec![(t!("Reload now"), Message::ReloadMods, true)]
            ),
        ]
        .spacing(10);

        let busy: Element<'a, Message> = match self.busy.as_deref() {
            Some(what) => container(text(what).size(12).color(c(p.warning)))
                .padding([8, 12])
                .width(Fill)
                .style(move |_| outlined(p.warning, 20.0))
                .into(),
            None => space().height(0).into(),
        };
        container(
            column![
                text(t!("Housekeeping")).size(20),
                text(t!(
                    "The jobs that keep the mod folder and the merged patch in order. Nothing here changes your mods' files."
                ))
                .size(12)
                .color(c(p.muted)),
                busy,
                scrollable(cards).height(Fill),
            ]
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

fn tool<'a>(p: &'a Palette, title: String, detail: String, glyph: &'static [u8], buttons: Vec<(String, Message, bool)>) -> Element<'a, Message> {
    let actions = row(buttons.into_iter().map(|(label, message, enabled)| {
        button(text(label).size(12))
            .padding([7, 14])
            .on_press_maybe(enabled.then_some(message))
            .style(move |_, s| pill(p.container_high, p.on_window, s))
            .into()
    }))
    .spacing(6);
    container(
        row![
            container(icon(glyph, 22, p.accent))
                .padding(12)
                .style(move |_| surface(p.container_high, p.on_window, 999.0)),
            column![text(title).size(15), text(detail).size(12).color(c(p.muted))].spacing(3).width(Fill),
            actions,
        ]
        .spacing(14)
        .align_y(iced::Center),
    )
    .padding(14)
    .width(Fill)
    .style(move |_| surface(p.container, p.on_window, 28.0))
    .into()
}

fn sheet_frame<'a>(p: &'a Palette, title: String, body: Element<'a, Message>, actions: Element<'a, Message>) -> Element<'a, Message> {
    let card = container(column![text(title).size(21), scrollable(container(body).padding(8.0)).height(430).width(Fill), actions,].spacing(16))
        .padding(24)
        .width(680)
        .max_height(720)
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

fn repair_now(library: &mut Library, remove: bool) -> Notice {
    let findings = repair::find(&library.user_dir, &library.state.mods);
    if findings.is_empty() {
        return Some((t!("Every descriptor points where its mod is."), false));
    }
    let orphans: &[repair::Orphan] = if remove { &findings.orphans } else { &[] };
    match repair::apply(&library.user_dir, &library.backup_dir, &findings.stale, orphans) {
        Ok(applied) => {
            let ids: Vec<String> = orphans.iter().map(|o| o.id.clone()).collect();
            if !ids.is_empty() {
                library.state.remove_mods(&ids);
            }
            for skipped in &applied.skipped {
                drukhal_core::diagnostics::log!("mods", "Left {} alone: {error}", skipped.id, error = skipped.error);
            }
            // The fixed descriptors are read again, so the paths match.
            let summary = library.reload_mods();
            let mut done = Vec::new();
            let fixed = findings.stale.len() - applied.skipped.len();
            if fixed > 0 {
                done.push(tnf!("fixed {count} path", "fixed {count} paths", count = fixed));
            }
            if !orphans.is_empty() {
                done.push(tnf!("removed {count} descriptor", "removed {count} descriptors", count = orphans.len()));
            }
            if !applied.skipped.is_empty() {
                done.push(tnf!(
                    "left {count} unreadable descriptor alone",
                    "left {count} unreadable descriptors alone",
                    count = applied.skipped.len()
                ));
            }
            if let Err(e) = summary {
                return Some((e, true));
            }
            Some((
                tf!(
                    "Repaired descriptors: {done}. Backup in {backup}",
                    done = done.join(", "),
                    backup = applied.backup.display()
                ),
                false,
            ))
        }
        Err(e) => Some((tf!("Could not repair descriptors: {error}", error = e), true)),
    }
}

fn repair_count(library: &Library) -> usize {
    let findings = repair::find(&library.user_dir, &library.state.mods);
    findings.stale.len() + findings.orphans.len()
}

fn requirement_rows(library: &Library) -> Vec<RequirementRow> {
    let mut rows = Vec::new();
    for &i in &library.state.enabled {
        let Some(m) = library.state.mods.get(i) else { continue };
        if m.requires.is_empty() {
            continue;
        }
        let needed = m
            .requires
            .iter()
            .map(|r| Needed {
                steam_id: r.steam_id,
                name: r.name.clone(),
                installed: library
                    .state
                    .mods
                    .iter()
                    .position(|x| x.descriptor.remote_file_id == Some(r.steam_id))
                    .map(|at| (at, library.state.enabled.contains(&at))),
            })
            .collect();
        rows.push(RequirementRow {
            id: m.id.clone(),
            name: drukhal_core::mods::display_name(m).to_owned(),
            needed,
        });
    }
    rows
}

fn when(snapshot: &Snapshot) -> String {
    let secs = snapshot.taken.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    match chrono_like(secs) {
        Some(text) => text,
        None => t!("an unknown time"),
    }
}

/// A local date and time from Unix seconds, without pulling in a date
/// library: enough for "when was this backup taken".
fn chrono_like(secs: u64) -> Option<String> {
    let secs = i64::try_from(secs).ok()?;
    let days = secs.div_euclid(86_400);
    let of_day = secs.rem_euclid(86_400);
    let (hour, minute) = (of_day / 3600, (of_day % 3600) / 60);
    Some(format!("{} {hour:02}:{minute:02}", civil_date(days)))
}

/// Days since 1970-01-01 as `YYYY-MM-DD` in UTC.
fn civil_date(days: i64) -> String {
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

fn contents(s: &Snapshot) -> String {
    match (s.merges, s.files) {
        (0, 0) => t!("no merges"),
        (m, 0) => tnf!("{count} merged object", "{count} merged objects", count = m),
        (0, f) => tnf!("{count} merged file", "{count} merged files", count = f),
        (m, f) => tf!(
            "{objects} and {files}",
            objects = tnf!("{count} merged object", "{count} merged objects", count = m),
            files = tnf!("{count} file", "{count} files", count = f)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_from_unix_seconds() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(19_723), "2024-01-01");
        assert_eq!(chrono_like(0).as_deref(), Some("1970-01-01 00:00"));
        assert_eq!(chrono_like(19_723 * 86_400 + 3_661).as_deref(), Some("2024-01-01 01:01"));
    }
}
