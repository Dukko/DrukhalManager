//! What the app works on: the game, the installed mods, the load order
//! and the collections, loaded at start-up the way the GTK version did,
//! and the steps that change them on disk (saving, switching collection,
//! launching). UI-free; the views only read it and call these.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use drukhal_core::load_order_state::State;
use drukhal_core::merge::ai::MergedScript;
use drukhal_core::merge::inline_scripts;
use drukhal_core::merge::patch::{self, Patch, Print, Target};
use drukhal_core::merge::snapshot;
use drukhal_core::mods::collections::{self, Collection, Collections};
use drukhal_core::mods::last_session::{self, LastSession};
use drukhal_core::mods::{self, Mod, archive, checks, saves};
use drukhal_core::paradox::{error_log, game, launcher_db, session, steam};
use drukhal_core::secrets;
use drukhal_core::settings::{self, Keyring, Settings};
use drukhal_core::{diagnostics, platform};

pub struct Library {
    pub user_dir: PathBuf,
    pub backup_dir: PathBuf,
    /// Where the collections are saved. Tests point this at a temp dir so
    /// they can't overwrite the user's real collections.
    pub collections_path: PathBuf,
    /// Where the settings are saved, for the same reason.
    pub settings_path: PathBuf,
    pub game: Option<game::GameInstall>,
    pub settings: Settings,
    pub collections: Collections,
    pub state: State,
    /// Why the mods couldn't be read, if they couldn't.
    pub error: Option<String>,
    /// Each mod's problems (outdated, a requirement off or missing), by
    /// index into `state.mods`, for the current load order.
    pub issues: HashMap<usize, Vec<checks::Issue>>,
    /// Cached Steam Workshop signals (delisted, deprecation, version confirm),
    /// keyed by Workshop item id.
    pub workshop_signals: HashMap<u64, mods::workshop_signals::Signal>,
    /// The active collection's merged patch, once it could be opened.
    pub patch: Option<Patch>,
    /// Its merges whose mods (or the game) changed since, from the last check.
    pub stale: Vec<patch::Stale>,
    /// The last conflict scan, for checking the patch against.
    pub analysis: Option<std::sync::Arc<drukhal_core::merge::scan::Analysis>>,
    /// The enabled Workshop mods' versions when the game was last launched
    /// from here, to tell which ones Steam changed since.
    pub last_session: Option<LastSession>,
    /// How many times the load order was saved, for noticing a save made
    /// somewhere else.
    pub saves: u32,
    /// Whether the merged patch is being moved to another folder: it is
    /// closed, and nothing may open or write it, or it would reappear at the
    /// old path.
    pub moving_patch: bool,
}

impl Library {
    pub fn moving_patch(&self) -> bool {
        self.moving_patch
    }

    pub fn set_moving_patch(&mut self, moving: bool) {
        self.moving_patch = moving;
    }

    /// The open patch, for writing. Refused while the patch is moving.
    fn writable_patch(&mut self) -> Result<&mut Patch, String> {
        if self.moving_patch() {
            return Err(t!("The merged patch is moving…"));
        }
        self.patch.as_mut().ok_or_else(|| t!("The merged patch couldn't be opened"))
    }

    /// Finds the game and the mods, and reads the load order and the
    /// collections. Blocking: a few hundred small files.
    ///
    /// Also gives the problem with the settings, if they couldn't be read:
    /// the broken file was kept aside, so the next save can't replace it
    /// with defaults, and the user is told what happened.
    pub fn load() -> (Self, Option<String>) {
        let home = platform::home_dir();
        let (settings, settings_problem) = load_settings(&settings::path());
        let options = &settings.game;
        let libraries = steam::library_folders(&home);
        let game = match &options.executable {
            Some(exe) => game::from_executable(exe).ok(),
            None => game::find(&libraries),
        };
        let user_dir = options
            .data_dir
            .clone()
            .unwrap_or_else(|| steam::resolve_stellaris_user_dir(&libraries, game.as_ref().map(|g| (g.dir.as_path(), g.is_windows_build()))));
        let workshop_dirs = steam::workshop_dirs(&home, steam::STELLARIS_APP_ID);
        // Mods subscribed or updated since the Paradox Launcher last ran.
        for error in mods::sync::sync(&user_dir, &workshop_dirs).errors {
            diagnostics::log!("mods", "{error}");
        }
        for error in mods::extra::link(&user_dir, options.extra_mod_dir.as_deref()).errors {
            diagnostics::log!("mods", "{error}");
        }
        let (found, error) = match mods::discover(&user_dir, &workshop_dirs) {
            Ok(found) => (found, None),
            Err(e) => {
                diagnostics::log!("app", "Could not read the mods: {e}");
                (Vec::new(), Some(e.to_string()))
            }
        };
        diagnostics::log!(
            "app",
            "{} mods found; game {}",
            found.len(),
            game.as_ref().and_then(|g| g.version.as_deref()).unwrap_or("not found")
        );
        let mut state = State::new(found);
        // What the mods' Workshop pages say they need, from the last fetch.
        let requirements = mods::requirements::Cache::load(&mods::requirements::Cache::path());
        requirements.apply(&mut state.mods, &settings.ignored_requirements);
        let collections = load_collections(&state);
        let workshop_signals = {
            let gv = game.as_ref().and_then(|g| g.version.as_deref());
            let gc = game.as_ref().and_then(|g| g.codename());
            mods::workshop_signals::Cache::load(&mods::workshop_signals::Cache::path()).signals_for(gv, gc)
        };
        let mut library = Self {
            user_dir,
            backup_dir: platform::data_dir().join("backups"),
            collections_path: collections::path(),
            settings_path: settings::path(),
            game,
            settings,
            collections,
            state,
            error,
            issues: HashMap::new(),
            workshop_signals,
            patch: None,
            stale: Vec::new(),
            analysis: None,
            last_session: LastSession::load(&last_session::path()),
            saves: 0,
            moving_patch: false,
        };
        library.recheck();
        library.open_patch();
        (library, settings_problem)
    }

    /// Works the mods' problems out again, after the load order changed.
    pub fn recheck(&mut self) {
        let version = self.game.as_ref().and_then(|g| g.version.as_deref());
        drukhal_core::merge::modernize::set_game_version(version);
        self.issues = checks::check_with_signals_and_fine(
            &self.state.mods,
            &self.state.enabled,
            version,
            &self.workshop_signals,
            &self.settings.fine_for_game,
        );
    }

    /// Replaces cached Workshop signals and re-evaluates mod checks.
    pub fn set_workshop_signals(&mut self, signals: HashMap<u64, mods::workshop_signals::Signal>) {
        self.workshop_signals = signals;
        self.recheck();
    }

    pub fn game_version(&self) -> Option<&str> {
        self.game.as_ref().and_then(|g| g.version.as_deref())
    }

    /// Saves the load order to the game's `dlc_load.json`, the active
    /// collection, and the Paradox Launcher's playset. Returns what to
    /// tell the player.
    pub fn save(&mut self) -> Result<String, String> {
        if drukhal_core::paradox::process::running_paradox().any() {
            return Err(t!("Close Stellaris and the Paradox Launcher before saving the load order"));
        }
        let ids = self.state.enabled_ids();
        mods::load_order::save(&self.user_dir, &self.backup_dir, &ids).map_err(|e| tf!("Could not save load order: {error}", error = e))?;
        let active = self.collections.active.clone();
        if let Some(c) = self.collections.get_mut(&active) {
            c.update(ids, &self.state.mods);
        }
        if let Err(e) = self.collections.save(&self.collections_path) {
            return Err(tf!("Could not save collections: {error}", error = e));
        }
        self.state.dirty = false;
        self.saves += 1;
        Ok(self.sync_launcher())
    }

    /// Mirrors the saved load order into the Paradox Launcher's playsets.
    fn sync_launcher(&self) -> String {
        let playset: Vec<launcher_db::PlaysetMod> = self
            .state
            .enabled
            .iter()
            .map(|&i| {
                let m = &self.state.mods[i];
                launcher_db::PlaysetMod {
                    registry_id: m.id.clone(),
                    steam_id: m.descriptor.remote_file_id,
                    name: mods::display_name(m).to_owned(),
                    dir: m.content.clone(),
                    is_archive: m.descriptor.is_archive,
                    tags: m.descriptor.tags.clone(),
                    supported_version: m.descriptor.game_version().to_owned(),
                    steam: m.steam,
                }
            })
            .collect();
        let name = collections::playset_name(&self.collections.active);
        match launcher_db::sync(&self.user_dir, &self.backup_dir, &name, &playset) {
            Ok(None) => t!("Load order saved"),
            Ok(Some(synced)) => {
                if !synced.registered.is_empty() {
                    diagnostics::log!(
                        "launcher",
                        "Registered {} mod(s) with Paradox Launcher: {}",
                        synced.registered.len(),
                        synced.registered.join(", ")
                    );
                }
                if synced.missing.is_empty() {
                    tf!("Load order saved and set as the “{playset}” playset in the Paradox Launcher", playset = name)
                } else {
                    diagnostics::log!(
                        "launcher",
                        "Paradox Launcher doesn't know {} enabled mod(s): {}",
                        synced.missing.len(),
                        synced.missing.join(", ")
                    );
                    tnf!(
                        "Load order saved. The Paradox Launcher doesn't know {count} mod yet: {names}",
                        "Load order saved. The Paradox Launcher doesn't know {count} mods yet: {names}",
                        count = synced.missing.len(),
                        names = preview_names(&synced.missing)
                    )
                }
            }
            Err(e) => tf!("Load order saved, but the Paradox Launcher's playset wasn't updated: {error}", error = e),
        }
    }

    /// Makes `name` the active collection and its mods the load order,
    /// saving the current one first if it has changes.
    pub fn switch_collection(&mut self, name: &str) -> Result<String, String> {
        if name == self.collections.active || self.collections.get(name).is_none() {
            return Ok(String::new());
        }
        if self.state.dirty {
            self.save()?;
        }
        let previous = self.collections.active.clone();
        self.collections.active = name.to_owned();
        let mods = self.collections.active().mods.clone();
        self.state.switch_history(&previous, name);
        let missing = self.state.replace_enabled_ids(&mods);
        let saved = self.save()?;
        self.recheck();
        self.open_patch();
        Ok(if missing.is_empty() {
            saved
        } else {
            tnf!(
                "{count} mod in this collection isn't installed; it keeps its place for when it's back",
                "{count} mods in this collection aren't installed; they keep their place for when they're back",
                count = missing.len()
            )
        })
    }

    /// Whether switching to `name` would leave unsaved changes behind, so
    /// the player should be asked first.
    pub fn switch_loses_changes(&self, name: &str) -> bool {
        self.state.dirty && name != self.collections.active && self.collections.get(name).is_some()
    }

    /// Whether the load order the game has no longer matches the active
    /// collection, which something else (the Paradox Launcher) changed.
    pub fn drifted_from_collection(&self) -> bool {
        let saved = self.collections.active().installed(&self.state.mods);
        drifted(&saved, &self.state.enabled_ids())
    }

    /// Starts a collection holding the current load order, and switches to it.
    pub fn new_collection(&mut self) -> Result<String, String> {
        if self.state.dirty {
            self.save()?;
        }
        let name = self.collections.unique_name(&t!("New Collection"));
        let name = self.collections.add(&name, self.state.enabled_ids());
        self.collections.active = name.clone();
        self.save()?;
        Ok(tf!("Started the collection “{name}” from this load order", name = name))
    }

    /// Saves if needed and starts the game directly with the launch options
    /// from Preferences (via `flatpak-spawn --host` in the Flatpak, falling
    /// back to Steam if host spawning is unavailable).
    pub fn launch(&mut self, resume: bool) -> Result<String, String> {
        let Some(game) = self.game.clone() else {
            return Err(t!("Stellaris wasn't found. Set where it is in Preferences."));
        };
        if self.state.dirty {
            self.save()?;
        } else {
            let notice = self.sync_launcher();
            diagnostics::log!("game", "{notice}");
        }
        diagnostics::log!(
            "game",
            "Launching with {} enabled mods{}",
            self.state.enabled.len(),
            if resume { ", continuing the last save" } else { "" }
        );
        if cfg!(unix) && game.is_windows_build() {
            diagnostics::log!("game", "Windows build detected on Unix; launching through Steam");
            return launch_through_steam(resume);
        }
        let mut options = game::LaunchOptions::parse(&self.settings.game.launch_args)
            .map_err(|error| tf!("Check the game launch options in Preferences: {error}", error = error))?;
        if resume {
            options.args.push(game::CONTINUE.to_owned());
        }
        match game.launch(&options) {
            Ok(mut child) => {
                // Reaped when the game exits.
                std::thread::spawn(move || drop(child.wait()));
                Ok(t!("Starting Stellaris…"))
            }
            Err(e) if platform::is_flatpak() => {
                diagnostics::log!("game", "Host launch failed ({e}), falling back to Steam");
                launch_through_steam(resume)
            }
            Err(e) => Err(tf!("Could not start Stellaris: {error}", error = e)),
        }
    }

    pub fn mod_at(&self, i: usize) -> &Mod {
        &self.state.mods[i]
    }

    /// The name a mod goes by: the player's alias for it, else its own.
    pub fn display_name(&self, i: usize) -> &str {
        let m = self.mod_at(i);
        self.settings.aliases.get(&m.id).map_or_else(|| mods::display_name(m), String::as_str)
    }

    /// The last session's `error.log`, with each error credited to the mod
    /// whose copy of the file loads.
    pub fn error_report(&self) -> error_log::Report {
        let src = std::fs::read(error_log::path(&self.user_dir))
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let mods: Vec<error_log::LogMod> = self
            .state
            .enabled
            .iter()
            .map(|&i| {
                let m = &self.state.mods[i];
                error_log::LogMod {
                    id: m.id.clone(),
                    name: self.display_name(i).to_owned(),
                    root: m.content.as_deref().and_then(archive::cached),
                    steam_id: m.descriptor.remote_file_id,
                    is_patch: patch::is_patch(&m.id),
                }
            })
            .collect();
        error_log::analyze(&src, &mods)
    }

    /// The save the game would continue, if it's still there.
    pub fn last_save(&self) -> Option<session::LastSave> {
        session::last_save(&self.user_dir)
    }

    /// The campaigns played from here, as last recorded.
    pub fn recorded_saves(&self) -> saves::Saves {
        saves::Saves::load(&saves::path())
    }

    /// The load order about to be played, to record when the session ends.
    pub fn played(&self) -> saves::Played {
        let mods = self.state.enabled_ids();
        let names = self
            .state
            .enabled
            .iter()
            .map(|&i| (self.state.mods[i].id.clone(), self.display_name(i).to_owned()))
            .collect();
        saves::Played {
            empire: String::new(),
            date: String::new(),
            collection: self.collections.active.clone(),
            mods,
            names,
            at: 0,
        }
    }

    /// The campaign the last save belongs to and the save itself, when it
    /// was played from here before.
    pub fn campaign_of_last_save(&self) -> Option<(saves::Played, session::LastSave)> {
        let last = self.last_save()?;
        let campaign = self.recorded_saves().campaigns.get(&last.folder).cloned()?;
        Some((campaign, last))
    }

    /// Remembers the campaign a session saved, if it saved one. Returns the
    /// empire's name, for the notice.
    pub fn record_session(&self, started: SystemTime, mut played: saves::Played) -> Option<String> {
        if !session::saved_since(&self.user_dir, started) {
            return None;
        }
        let last = self.last_save()?;
        played.empire = last.empire.clone();
        played.date = last.date.clone();
        played.at = saves::now();
        let path = saves::path();
        let mut all = saves::Saves::load(&path);
        all.record(&last.folder, played);
        if let Err(e) = all.save(&path) {
            diagnostics::log!("saves", "Could not remember the save's mods: {e}");
            return None;
        }
        Some(last.empire)
    }

    /// The Workshop ids in the load order.
    pub fn enabled_workshop_ids(&self) -> Vec<u64> {
        self.state
            .enabled
            .iter()
            .filter_map(|&i| self.state.mods[i].descriptor.remote_file_id)
            .collect()
    }

    /// When Steam last updated each installed Workshop item.
    pub fn workshop_times(&self) -> HashMap<u64, u64> {
        steam::updated_times(&steam::workshop_dirs(&platform::home_dir(), steam::STELLARIS_APP_ID))
    }

    /// Remembers the enabled mods' versions as the game starts, so the next
    /// session can say which ones Steam changed in between.
    pub fn remember_session(&mut self) {
        let session = LastSession::starting(saves::now(), &self.enabled_workshop_ids(), &self.workshop_times());
        if let Err(e) = session.save(&last_session::path()) {
            diagnostics::log!("session", "Could not remember the mods' versions: {e}");
        }
        self.last_session = Some(session);
    }

    /// Applies the keyring's answer from start-up: the AI key isn't in the
    /// settings file, so the UI asks to set it up again until this fills it.
    /// Keeps whatever the user changed in Preferences while it was answering.
    pub fn apply_keyring(&mut self, mut found: Keyring) {
        let found_key = settings::api_key_mut(&mut found.settings.provider).trim().to_owned();
        if found.settings.key_in_keyring && !found_key.is_empty() && secrets::kind(&self.settings.provider) == secrets::kind(&found.settings.provider) {
            self.settings.key_in_keyring = true;
            let live_key = settings::api_key_mut(&mut self.settings.provider);
            if live_key.is_empty() {
                *live_key = found_key;
            }
        }
        if found.moved_steam_key.as_ref().is_some_and(|moved| self.settings.steam_key == *moved) {
            self.settings.steam_key.clear();
        }
    }

    /// Saves the collections as they are now.
    pub fn save_collections(&self) -> Result<(), String> {
        self.collections
            .save(&self.collections_path)
            .map_err(|e| tf!("Could not save collections: {error}", error = e))
    }

    pub fn game_dir(&self) -> Option<PathBuf> {
        self.game.as_ref().map(|g| g.dir.clone())
    }

    /// The active collection's merged patch, giving the collection one if
    /// it has none yet.
    pub fn patch_target(&mut self) -> Target {
        let user_dir = self.user_dir.clone();
        let legacy = Target::new(patch::LEGACY_FOLDER, "").root(&user_dir).is_dir();
        let (target, given) = self.collections.patch_target(legacy, |target| target.root(&user_dir).is_dir());
        if given && let Err(e) = self.collections.save(&self.collections_path) {
            diagnostics::log!("patch", "Could not save collections: {e}");
        }
        target
    }

    /// Opens the active collection's patch, so the views know what's merged.
    pub fn open_patch(&mut self) {
        if self.moving_patch() {
            return;
        }
        let target = self.patch_target();
        if self.patch.as_ref().is_some_and(|p| *p.target() == target) {
            return;
        }
        match patch::repair_outer_if_needed(&self.user_dir, &target) {
            Ok(true) => {
                diagnostics::log!("patch", "Repaired outer descriptor for {}", target.id());
                if let Some(m) = self.state.mods.iter_mut().find(|m| m.id == target.id()) {
                    if let Ok(src) = std::fs::read_to_string(self.user_dir.join(target.id()))
                        && let Ok(d) = mods::Descriptor::parse(&src)
                    {
                        m.descriptor = d;
                    }
                    m.content = Some(target.root(&self.user_dir));
                    m.error = None;
                }
            }
            Ok(false) => {}
            Err(e) => diagnostics::log!("patch", "Could not check outer descriptor for {}: {e}", target.id()),
        }
        self.patch = match Patch::open(&self.user_dir, &target) {
            Ok(p) => Some(p),
            Err(e) => {
                diagnostics::log!("patch", "Could not read the merged patch: {e}");
                None
            }
        };
        self.check_stale();
    }

    /// Each enabled mod's folder by id, and the game's, for checking the
    /// patch's merges against what their sources hold now.
    pub(crate) fn stale_roots(&self) -> HashMap<String, PathBuf> {
        let mut roots: HashMap<String, PathBuf> = self
            .state
            .enabled
            .iter()
            .filter_map(|&i| Some((self.state.mods[i].id.clone(), mods::archive::cached(self.state.mods[i].content.as_deref()?)?)))
            .collect();
        if let Some(dir) = self.game_dir() {
            roots.insert(patch::VANILLA.to_owned(), dir);
        }
        roots
    }

    /// Checks the patch's merges against their sources now, marking those
    /// whose only change can be taken as it is (a picked version that
    /// changed). The last scan, when there is one, knows every enabled
    /// mod's definitions, so merges also notice a mod that started defining
    /// their object after they were made.
    pub fn check_stale(&mut self) {
        let roots = self.stale_roots();
        let version = self.game_version().map(str::to_owned);
        let analysis = self.analysis.clone();
        let definitions = |category: &str, key: &str| -> Vec<(String, String, String)> {
            let Some(a) = &analysis else { return Vec::new() };
            a.report
                .defined
                .get(&(category.to_owned(), key.to_owned()))
                .map(|defs| {
                    defs.iter()
                        .filter_map(|d| Some((a.ids.get(d.mod_position)?.clone(), a.name(d.mod_position).to_owned(), d.file.clone())))
                        .collect()
                })
                .unwrap_or_default()
        };
        let shippers = |path: &str| -> Vec<(String, String)> {
            let Some(a) = &analysis else { return Vec::new() };
            a.report
                .shippers_for(path)
                .map(|mods| {
                    mods.iter()
                        .filter_map(|(position, _)| Some((a.ids.get(*position)?.clone(), a.name(*position).to_owned())))
                        .collect()
                })
                .unwrap_or_default()
        };
        self.stale = match self.patch.as_mut() {
            Some(patch) => patch.check_with(&roots, version.as_deref(), &definitions, &shippers),
            None => Vec::new(),
        };
    }

    /// Build validation context carrying source roots, active non-patch load order,
    /// and any fresh scan definitions so single-source overrides are distinguished
    /// accurately from truly redundant merges.
    pub fn validation_context(&self) -> patch::ValidationContext {
        let load_order: Vec<String> = self
            .state
            .enabled
            .iter()
            .map(|&i| self.state.mods[i].id.clone())
            .filter(|id| !patch::is_patch(id))
            .collect();
        let extra_definitions = self.analysis.as_ref().filter(|a| a.revision == self.state.revision).map(|a| {
            a.report
                .defined
                .iter()
                .map(|(k, defs)| {
                    let list = defs.iter().filter_map(|d| Some((a.ids.get(d.mod_position)?.clone(), d.file.clone()))).collect();
                    (k.clone(), list)
                })
                .collect()
        });
        patch::ValidationContext {
            roots: Some(self.stale_roots()),
            load_order: Some(load_order),
            extra_definitions,
        }
    }

    /// Ensures the active collection's patch exists in the load order and is
    /// pinned last, then saves the load order and rechecks requirements.
    pub fn pin_patch_last(&mut self) -> Result<String, String> {
        let target = self.patch_target();
        if !target.root(&self.user_dir).is_dir() && !self.state.mods.iter().any(|m| m.id == target.id()) {
            return Err(t!("No merged patch yet"));
        }
        let index = self.ensure_patch_mod_index(&target);
        if !self.state.enabled.contains(&index) {
            self.state.set_enabled(index, true);
        }
        self.state.pin_patch();
        self.save()?;
        self.recheck();
        Ok(tf!("Pinned “{name}” last in load order", name = target.name.as_str()))
    }

    /// Remembers where the user placed the enabled non-patch mods in `indices`
    /// (directly below whichever enabled mod now sits above each, or at the top)
    /// so Smart Sort keeps them there, and saves settings.
    pub fn record_manual_placements(&mut self, indices: &[usize]) -> Option<(String, bool)> {
        let mut positioned: Vec<(usize, usize)> = indices
            .iter()
            .copied()
            .filter(|&i| self.state.mods.get(i).is_some_and(|m| !patch::is_patch(&m.id)))
            .filter_map(|i| self.state.enabled.iter().position(|&e| e == i).map(|at| (at, i)))
            .collect();
        if positioned.is_empty() {
            return None;
        }
        positioned.sort_unstable();
        positioned.dedup();
        for (at, i) in positioned {
            let id = self.state.mods[i].id.clone();
            let above = at.checked_sub(1).map(|p| self.state.mods[self.state.enabled[p]].id.clone());
            mods::smart_sort::place_by_hand(&mut self.settings.placed_below, &id, above.as_deref());
        }
        self.save_settings().err().map(|e| (e, true))
    }

    /// Backs up the merged patch and renames any tracked or untracked `.txt`
    /// files whose FIOS/LIOS prefix puts them at the wrong end of their folder.
    pub fn fix_patch_prefixes(&mut self) -> Result<usize, String> {
        if self.moving_patch() {
            return Err(t!("The merged patch is moving…"));
        }
        let target = self.patch_target();
        let root = target.root(&self.user_dir);
        if !root.is_dir() {
            return Err(t!("No merged patch yet"));
        }
        let before_misplaced = patch::validate_dir(&root, None).map(|r| r.misplaced_prefixes.len()).unwrap_or(0);
        self.backup_patch("Before fixing prefixes")?;
        if self.patch.is_none() {
            self.patch = Some(Patch::open(&self.user_dir, &target).map_err(|e| tf!("Could not open the merged patch: {error}", error = e))?);
        }
        let game_dir = self.game_dir();
        let moved = self
            .writable_patch()?
            .fix_misplaced_prefixes(game_dir.as_deref())
            .map_err(|e| tf!("Could not rename patch files: {error}", error = e))?;
        let after_misplaced = patch::validate_dir(&root, None).map(|r| r.misplaced_prefixes.len()).unwrap_or(0);
        self.check_stale();
        Ok(moved.max(before_misplaced.saturating_sub(after_misplaced)))
    }

    /// Copies the active collection's merged patch into its backups, for
    /// the caller to change it afterwards. When this fails nothing may be
    /// changed: the change couldn't be undone.
    pub fn backup_patch(&mut self, reason: &str) -> Result<(), String> {
        if self.moving_patch() {
            return Err(t!("The merged patch is moving…"));
        }
        let target = match &self.patch {
            Some(patch) => patch.target().clone(),
            None => self.patch_target(),
        };
        snapshot::take(&self.user_dir, &target, &self.backup_dir, reason)
            .map(drop)
            .map_err(|e| tf!("Could not back up the merged patch first, so nothing was changed: {error}", error = e))
    }

    /// Takes a merge (object or file) out of the patch.
    pub fn remove_merge(&mut self, object: Option<&(String, String)>, path: &str) -> Result<String, String> {
        self.remove_entries(&[(object.cloned(), path.to_owned())])
    }

    /// Takes several merges out of the patch with one backup. A failure says
    /// how many were removed before it.
    pub fn remove_merges(&mut self, merges: &[patch::Stale]) -> Result<String, String> {
        let entries: Vec<(Option<(String, String)>, String)> = merges.iter().map(|s| (s.object.clone(), s.path.clone())).collect();
        self.remove_entries(&entries)
    }

    /// Takes every merge (objects and files) out of the patch with one backup.
    pub fn remove_all_merges(&mut self) -> Result<String, String> {
        let Some(patch) = &self.patch else {
            return Err(t!("No merged patch yet"));
        };
        let mut entries: Vec<(Option<(String, String)>, String)> = patch
            .merges()
            .iter()
            .map(|m| (Some((m.category.clone(), m.key.clone())), m.file.clone()))
            .collect();
        entries.extend(patch.files().iter().map(|f| (None, f.path.clone())));
        self.remove_entries(&entries)
    }

    /// Restores the most recent patch backup snapshot.
    pub fn restore_latest_backup(&mut self) -> Result<String, String> {
        if self.moving_patch() {
            return Err(t!("The merged patch is moving…"));
        }
        let target = match &self.patch {
            Some(patch) => patch.target().clone(),
            None => self.patch_target(),
        };
        let Some(snapshot) = snapshot::list(&self.backup_dir, &target).into_iter().next() else {
            return Err(t!("No backup to restore"));
        };
        // Dropped first: it would otherwise write its old records back.
        self.patch = None;
        snapshot::restore(&self.user_dir, &target, &self.backup_dir, &snapshot).map_err(|e| tf!("Could not restore the backup: {error}", error = e))?;
        self.patch = patch::Patch::open(&self.user_dir, &target).ok();
        self.check_stale();
        Ok(t!("Restored the merged patch from the last backup"))
    }

    /// Takes any chosen set of merges (objects and files) out of the patch
    /// with one backup.
    pub fn remove_entries(&mut self, entries: &[(Option<(String, String)>, String)]) -> Result<String, String> {
        self.writable_patch()?;
        if entries.is_empty() {
            return Err(t!("Nothing to remove: the merges changed since the last check"));
        }
        self.backup_patch(snapshot::BEFORE_REMOVING)?;
        let patch = self.writable_patch()?;
        let mut done = 0;
        let mut failure = None;
        for (object, path) in entries {
            let result = match object {
                Some((category, key)) => patch.remove(category, key),
                None => patch.remove_file(path),
            };
            match result {
                Ok(()) => done += 1,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        self.check_stale();
        match (failure, entries) {
            (Some(e), [_]) => Err(tf!("Could not change the merged patch: {error}", error = e)),
            (Some(e), _) => Err(tf!(
                "Removed {done} of {total}, then failed: {error}",
                done = done,
                total = entries.len(),
                error = e
            )),
            (None, [(object, path)]) => Ok(tf!(
                "Removed {what} from the merged patch",
                what = object.as_ref().map_or(path.as_str(), |(_, k)| k.as_str())
            )),
            (None, _) => Ok(tnf!(
                "Removed {count} merge from the patch",
                "Removed {count} merges from the patch",
                count = entries.len()
            )),
        }
    }

    /// Checks the patch again and returns the merges of `untracked`'s kind
    /// that were listed as out of date before and still are, as they are now.
    pub fn still_outdated(&mut self, untracked: bool) -> Vec<patch::Stale> {
        let before: Vec<patch::Stale> = self.stale.iter().filter(|s| s.untracked == untracked).cloned().collect();
        self.check_stale();
        self.stale
            .iter()
            .filter(|s| s.untracked == untracked && before.iter().any(|b| b.object == s.object && b.path == s.path))
            .cloned()
            .collect()
    }

    /// Replaces a picked version that its mod changed with the new one.
    pub fn update_pick(&mut self, stale: &patch::Stale) -> Result<String, String> {
        self.update_picks(Some(stale))
    }

    /// Replaces every picked version whose mod changed with the new one, or
    /// only `only`'s, with one backup. The mods are read again, so only what
    /// can still be updated is. A failure says how many were updated first.
    pub fn update_picks(&mut self, only: Option<&patch::Stale>) -> Result<String, String> {
        let roots = self.stale_roots();
        let version = self.game_version().map(str::to_owned);
        let user_dir = self.user_dir.clone();
        let patch = self.writable_patch()?;
        let picks: Vec<patch::Pick> = patch
            .picks_to_update(&roots)
            .into_iter()
            .filter(|p| only.is_none_or(|stale| p.matches(stale)))
            .collect();
        if picks.is_empty() {
            self.check_stale();
            return Err(if only.is_some() {
                t!("There's no newer version to take")
            } else {
                t!("Nothing to update: the mods changed again since the last check")
            });
        }
        let total = picks.len();
        self.backup_patch(snapshot::BEFORE_UPDATING_PICKS)?;
        let patch = self.writable_patch()?;
        let mut done = 0;
        let mut failure = None;
        for pick in picks {
            match patch.update_picks(&user_dir, version.as_deref(), vec![pick]) {
                Ok(()) => done += 1,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        self.check_stale();
        match (failure, only) {
            (Some(e), Some(_)) => Err(tf!("Could not change the merged patch: {error}", error = e)),
            (Some(e), None) => Err(tf!("Updated {done} of {total}, then failed: {error}", done = done, total = total, error = e)),
            (None, Some(_)) => Ok(t!("Took the new version")),
            (None, None) => Ok(tnf!(
                "Took the new version of {count} pick",
                "Took the new versions of {count} picks",
                count = total
            )),
        }
    }

    /// Keeps each merge as it is, tracking the given prints (what its
    /// sources hold now). Returns how many were kept; a failure says how
    /// many were before it.
    pub fn keep_merges(&mut self, merges: &[(patch::Stale, Vec<Print>)]) -> Result<usize, String> {
        let version = self.game_version().map(str::to_owned);
        let patch = self.writable_patch()?;
        let mut kept = 0;
        let mut failure = None;
        for (stale, prints) in merges {
            let result = match (&stale.object, stale.content && !stale.untracked) {
                (Some((category, key)), true) => patch.accept(category, key),
                _ => patch.track(stale.object.as_ref(), &stale.path, prints.clone(), version.as_deref()),
            };
            match result {
                Ok(()) => kept += 1,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        self.check_stale();
        match failure {
            Some(e) => Err(tf!(
                "Kept {kept} of {total}, then failed: {error}",
                kept = kept,
                total = merges.len(),
                error = e
            )),
            None => Ok(kept),
        }
    }

    /// Keeps a stale merge as it is: changes from now on are noticed
    /// again, against `prints` (what its sources hold now).
    pub fn keep_merge(&mut self, stale: &patch::Stale, prints: Vec<Print>) -> Result<String, String> {
        let version = self.game_version().map(str::to_owned);
        let patch = self.writable_patch()?;
        let result = match (&stale.object, stale.content && !stale.untracked) {
            // Only the saved script changed: accept it as it is.
            (Some((category, key)), true) => patch.accept(category, key),
            _ => patch.track(stale.object.as_ref(), &stale.path, prints, version.as_deref()),
        };
        result.map_err(|e| tf!("Could not change the merged patch: {error}", error = e))?;
        self.check_stale();
        Ok(t!("Kept as it is; changes to its mods will be noticed from now on"))
    }

    /// Whether the patch has a merge for this object.
    pub fn merged(&self, category: &str, key: &str) -> bool {
        self.patch.as_ref().is_some_and(|p| p.get(category, key).is_some())
    }

    /// Whether the patch ships its own copy of this file.
    pub fn merged_file(&self, path: &str) -> bool {
        self.patch.as_ref().is_some_and(|p| p.get_file(path).is_some())
    }

    /// Saves a merged object into the patch. Returns what to tell the player.
    pub fn save_merge(&mut self, category: &str, key: &str, script: &str, prints: Vec<Print>) -> Result<String, String> {
        self.open_patch();
        let game_dir = self.game_dir();
        let version = self.game_version().map(str::to_owned);
        let user_dir = self.user_dir.clone();
        let patch = self.writable_patch()?;
        patch
            .save_for_game(&user_dir, version.as_deref(), game_dir.as_deref(), category, key, script, prints)
            .map_err(|e| tf!("Could not save the merged patch: {error}", error = e))?;
        self.clear_ignored_key(&drukhal_core::merge::scan::object_key(category, key));
        self.clear_ignored_key(&crate::behind_view::ack_key(category, key));
        self.check_stale();
        self.patch_saved()
    }

    /// Saves a file, as one mod ships it, into the patch.
    pub fn save_file_merge(&mut self, path: &str, contents: &[u8], prints: Vec<Print>) -> Result<String, String> {
        self.open_patch();
        let version = self.game_version().map(str::to_owned);
        let user_dir = self.user_dir.clone();
        let patch = self.writable_patch()?;
        patch
            .save_file(&user_dir, version.as_deref(), path, contents, prints)
            .map_err(|e| tf!("Could not save the merged patch: {error}", error = e))?;
        self.clear_ignored_key(&drukhal_core::merge::scan::file_key(path));
        self.check_stale();
        self.patch_saved()
    }

    /// Saves a merged inline script into the patch under its script name.
    pub fn save_inline_script(&mut self, name: &str, script: &str, prints: Vec<Print>) -> Result<String, String> {
        let path = inline_scripts::file_path(name).ok_or_else(|| tf!("Unsafe inline script path: {name}", name = name))?;
        self.save_file_merge(&path, script.as_bytes(), prints)
    }

    /// Records which inline scripts a merged object calls.
    pub fn set_object_scripts(&mut self, category: &str, key: &str, names: Vec<String>) -> Result<(), String> {
        self.writable_patch()?
            .set_scripts(category, key, names)
            .map_err(|e| tf!("Could not change the merged patch: {error}", error = e.to_string()))?;
        self.check_stale();
        Ok(())
    }

    /// Records which inline scripts a merged file ships.
    pub fn set_file_scripts(&mut self, path: &str, names: Vec<String>) -> Result<(), String> {
        self.writable_patch()?
            .set_file_scripts(path, names)
            .map_err(|e| tf!("Could not change the merged patch: {error}", error = e.to_string()))?;
        self.check_stale();
        Ok(())
    }

    /// Saves a merged object with the inline scripts the merge brought:
    /// the scripts first, then the object, then which scripts it uses.
    pub fn save_merge_with_scripts(&mut self, category: &str, key: &str, script: &str, prints: Vec<Print>, scripts: &[MergedScript]) -> Result<String, String> {
        self.open_patch();
        self.writable_patch()?;
        for merged in scripts {
            self.save_inline_script(&merged.name, &merged.script, merged.prints.clone())?;
        }
        let message = self.save_merge(category, key, script, prints)?;
        self.set_object_scripts(category, key, scripts.iter().map(|s| s.name.clone()).collect())?;
        Ok(message)
    }

    fn ensure_patch_mod_index(&mut self, target: &Target) -> usize {
        match self.state.mods.iter().position(|m| m.id == target.id()) {
            Some(i) => i,
            None => {
                let descriptor = std::fs::read_to_string(self.user_dir.join(target.id()))
                    .ok()
                    .and_then(|src| mods::Descriptor::parse(&src).ok())
                    .unwrap_or_default();
                self.state.mods.push(Mod {
                    id: target.id(),
                    descriptor,
                    content: Some(target.root(&self.user_dir)),
                    source: mods::Source::Local,
                    load_position: None,
                    error: None,
                    steam: None,
                    requires: Vec::new(),
                });
                self.state.mods.len() - 1
            }
        }
    }

    /// Makes sure the patch is in the load order, last, once it has
    /// content, and saves the load order if it had to be added.
    fn patch_saved(&mut self) -> Result<String, String> {
        let target = self.patch_target();
        let index = self.ensure_patch_mod_index(&target);
        if self.state.enabled.contains(&index) {
            return Ok(tf!("Saved to {name}", name = target.name.as_str()));
        }
        // Pinned to the end, like every change.
        self.state.set_enabled(index, true);
        self.save()?;
        self.recheck();
        Ok(tf!(
            "Saved to {name}, which was added to the end of the load order",
            name = target.name.as_str()
        ))
    }

    /// Ignores conflicts by key (see `merge::scan`), or by an ignore rule
    /// line, and saves the settings.
    pub fn ignore(&mut self, key: Option<String>, rule: Option<String>) -> Result<(), String> {
        if let Some(key) = key {
            self.settings.ignored.insert(key);
        }
        if let Some(rule) = rule {
            if !self.settings.ignore_rules.is_empty() && !self.settings.ignore_rules.ends_with('\n') {
                self.settings.ignore_rules.push('\n');
            }
            self.settings.ignore_rules.push_str(&rule);
            self.settings.ignore_rules.push('\n');
        }
        self.save_settings()
    }

    /// Ignores a single conflict by key while recording the source
    /// fingerprints it had when ignored, so a later mod update can highlight it
    /// again.
    pub fn ignore_with_prints(&mut self, key: String, prints: Vec<Print>) -> Result<(), String> {
        if prints.is_empty() {
            self.settings.ignored_prints.remove(&key);
        } else {
            self.settings.ignored_prints.insert(key.clone(), prints);
        }
        self.settings.ignored.insert(key);
        self.save_settings()
    }

    /// Takes a key, or a rule line, out of what's ignored.
    pub fn unignore(&mut self, key: Option<&str>, rule: Option<&str>) -> Result<(), String> {
        if let Some(key) = key {
            self.settings.ignored.remove(key);
            self.settings.ignored_prints.remove(key);
        }
        if let Some(rule) = rule {
            self.settings.ignore_rules = self
                .settings
                .ignore_rules
                .lines()
                .filter(|l| l.trim() != rule.trim())
                .map(|l| format!("{l}\n"))
                .collect();
        }
        self.save_settings()
    }

    /// Clears every ignored conflict key and ignore rule (preserving script-check and game-update acknowledgments), and saves the settings.
    pub fn restore_all_ignored(&mut self) -> Result<(), String> {
        self.settings
            .ignored
            .retain(|k| k.starts_with("script-check:") || k.starts_with(crate::behind_view::ACK_PREFIX));
        self.settings
            .ignored_prints
            .retain(|k, _| k.starts_with("script-check:") || k.starts_with(crate::behind_view::ACK_PREFIX));
        self.settings.ignore_rules.clear();
        self.save_settings()
    }

    /// Removes a single ignored conflict key and its stored fingerprints once
    /// the conflict has been merged into the patch.
    fn clear_ignored_key(&mut self, key: &str) {
        let removed = self.settings.ignored.remove(key);
        let removed_prints = self.settings.ignored_prints.remove(key).is_some();
        if (removed || removed_prints)
            && let Err(e) = self.save_settings()
        {
            diagnostics::log!("settings", "Could not save settings after resolving ignored conflict: {e}");
        }
    }

    pub fn save_settings(&self) -> Result<(), String> {
        self.settings
            .save(&self.settings_path)
            .map_err(|e| tf!("Could not save settings: {error}", error = e))
    }

    /// Reads the installed mods again, after new descriptors appeared
    /// (frozen copies, a merge, an imported patch) or Steam changed
    /// something, keeping the load order, the collections and unsaved
    /// changes. Returns what to tell the player.
    pub fn reload_mods(&mut self) -> Result<String, String> {
        let home = platform::home_dir();
        let workshop_dirs = steam::workshop_dirs(&home, steam::STELLARIS_APP_ID);
        let extra = self.settings.game.extra_mod_dir.clone();
        // Mods added to or removed from the extra folder, and Workshop items
        // Steam downloaded since the last look.
        for error in mods::extra::link(&self.user_dir, extra.as_deref()).errors {
            diagnostics::log!("mods", "{error}");
        }
        let synced = mods::sync::sync(&self.user_dir, &workshop_dirs);
        for error in &synced.errors {
            diagnostics::log!("mods", "{error}");
        }
        let found = mods::discover(&self.user_dir, &workshop_dirs).map_err(|e| tf!("Could not reload mods: {error}", error = e))?;
        let before: std::collections::HashSet<String> = self.state.mods.iter().map(|m| m.id.clone()).collect();
        let (added, removed) = self.state.reload(found);
        // Mods the active collection kept a place for go back in it.
        let returned: std::collections::HashSet<String> = self.state.mods.iter().map(|m| m.id.clone()).filter(|id| !before.contains(id)).collect();
        let active = self.collections.active().mods.clone();
        let restored = self.state.restore_returned(&active, &returned);
        let requirements = mods::requirements::Cache::load(&mods::requirements::Cache::path());
        requirements.apply(&mut self.state.mods, &self.settings.ignored_requirements);
        self.error = None;
        self.recheck();
        self.open_patch();
        Ok(reload_summary(&added, &synced.updated, &removed, &restored))
    }

    /// Takes in the outcome of deleting a local mod (its descriptor and
    /// folder moved to the backups folder): the mods are read again once
    /// anything changed. Returns what to tell the player.
    pub fn deleted(&mut self, name: &str, result: Result<mods::remove::Removed, String>) -> Result<String, String> {
        let removed = result.map_err(|e| tf!("Could not delete {name}: {error}", name = name, error = e))?;
        diagnostics::log!("mods", "Deleted {name}");
        let reloaded = self.reload_mods();
        let folder = removed.backup.as_ref().map(|dir| dir.display().to_string()).unwrap_or_default();
        let mut problems = Vec::new();
        if let Some(error) = &removed.load_order_error {
            problems.push(if folder.is_empty() {
                tf!("Could not remove {name} from the load order: {error}", name = name, error = error)
            } else {
                tf!(
                    "Moved {name} to {folder}, but the load order could not be updated: {error}",
                    name = name,
                    folder = &folder,
                    error = error
                )
            });
        }
        if let Some(path) = &removed.leftover {
            problems.push(tf!(
                "Copied {name} to {folder}, but the original could not be fully removed: {path}",
                name = name,
                folder = &folder,
                path = path.display()
            ));
        }
        if let Err(error) = reloaded {
            problems.push(error);
        }
        if !problems.is_empty() {
            return Err(problems.join("; "));
        }
        Ok(if folder.is_empty() {
            tf!("Removed {name} from the load order", name = name)
        } else {
            tf!("Deleted {name}. A copy is in {folder}", name = name, folder = folder)
        })
    }

    /// Where the active collection's merged patch moves to: the Extra Mod
    /// Folder, or back to the game's mod folder if it's there already.
    pub fn plan_patch_move(&mut self) -> Result<(Target, Target), String> {
        let from = self.patch_target();
        if !from.root(&self.user_dir).is_dir() {
            return Err(t!("This collection has no merged patch yet"));
        }
        let to_dir = if from.dir.is_some() {
            None
        } else {
            match self.settings.game.extra_mod_dir.clone() {
                Some(dir) => Some(dir),
                None => return Err(t!("Choose an Extra Mod Folder in Preferences → Game first")),
            }
        };
        let to = from.clone().in_dir(to_dir);
        Ok((from, to))
    }

    /// Remembers where `collection`'s patch is after the move from `from` to
    /// `to` ended with `moved`, and reads the mods again so the list finds it
    /// there. After a failure the patch is taken to be where its files are.
    pub fn patch_moved(&mut self, collection: &str, from: &Target, to: &Target, moved: Result<(), String>) -> Result<String, String> {
        self.set_moving_patch(false);
        let mut problems = Vec::new();
        let chosen = match moved {
            Ok(()) => to,
            Err(error) => match whereabouts(&self.user_dir, from, to) {
                Whereabouts::Old | Whereabouts::Neither => {
                    problems.push(tf!("Could not move the merged patch: {error}", error = error));
                    from
                }
                Whereabouts::New => {
                    problems.push(tf!("The merged patch moved, but finishing the move failed: {error}", error = error));
                    to
                }
                Whereabouts::Both => {
                    problems.push(tf!(
                        "Could not finish moving the merged patch: {error}. It is now in {new}, and the old copy remains in {old}; delete one of them by hand.",
                        error = error,
                        new = to.root(&self.user_dir).display().to_string(),
                        old = from.root(&self.user_dir).display().to_string()
                    ));
                    to
                }
            },
        };
        self.set_patch_dir(collection, chosen);
        if let Err(e) = self.save_collections() {
            problems.push(e);
        }
        self.patch = None;
        if let Err(e) = self.reload_mods() {
            problems.push(e);
        }
        if !problems.is_empty() {
            return Err(problems.join(" · "));
        }
        let place = match &chosen.dir {
            Some(dir) => dir.display().to_string(),
            None => t!("the game's mod folder"),
        };
        Ok(tf!("Moved {name} to {place}", name = chosen.name.as_str(), place = place))
    }

    /// Records where `collection`'s merged patch is kept.
    pub fn set_patch_dir(&mut self, collection: &str, target: &Target) {
        if let Some(c) = self.collections.get_mut(collection) {
            c.patch_dir = target.dir.clone();
        }
    }

    /// Adds `c` under a unique name and makes it the active collection, its
    /// mods the load order. Returns the name it was added under.
    pub fn adopt_collection(&mut self, c: Collection) -> Result<String, String> {
        if self.state.dirty {
            self.save()?;
        }
        let name = self.collections.add_collection(c);
        self.collections.active = name.clone();
        self.save_collections()?;
        self.apply_collection(&name)?;
        Ok(name)
    }

    /// Renames the active collection to `to` (disambiguating if needed) and
    /// updates its patch folder, descriptors, backups, and in-memory state.
    /// Returns the new name when it actually changed.
    pub fn rename_collection(&mut self, to: &str) -> Result<Option<String>, String> {
        let from = self.collections.active.clone();
        let old_patch = self.collections.get(&from).and_then(|c| c.patch.clone().map(|f| (f, c.patch_dir.clone())));
        let Some(to) = self.collections.rename(&from, to) else {
            return Ok(None);
        };
        if to == from {
            return Ok(None);
        }
        self.state.rename_collection(&from, &to);
        if let Some((old_folder, patch_dir)) = old_patch {
            let old_target = Target::new(&old_folder, &from).in_dir(patch_dir.clone());
            let new_folder = patch::folder_for(&to, |f| {
                if f == old_folder {
                    return false;
                }
                let candidate = Target::new(f, &to).in_dir(patch_dir.clone());
                candidate.root(&self.user_dir).exists()
                    || self.user_dir.join(candidate.id()).exists()
                    || self.collections.list.iter().any(|c| c.name != to && c.patch.as_deref() == Some(f))
            });
            let new_target = Target::new(&new_folder, &to).in_dir(patch_dir);
            if let Err(e) = patch::rename(&self.user_dir, &old_target, &new_target) {
                diagnostics::log!("patch", "Could not rename the merged patch: {e}");
                let fallback = Target::new(&old_folder, &to).in_dir(new_target.dir.clone());
                if let Err(e) = patch::link(&self.user_dir, &fallback) {
                    diagnostics::log!("patch", "Could not rename the merged patch descriptor: {e}");
                }
                self.state.rename_mod(&old_target.id(), &old_target.id(), &fallback.name, None);
            } else {
                let (old_id, new_id) = (old_target.id(), new_target.id());
                if let Some(c) = self.collections.get_mut(&to) {
                    c.patch = Some(new_folder);
                    if old_id != new_id {
                        for id in &mut c.mods {
                            if *id == old_id {
                                *id = new_id.clone();
                            }
                        }
                        if c.names.remove(&old_id).is_some() {
                            c.names.insert(new_id.clone(), new_target.name.clone());
                        }
                    } else if c.names.contains_key(&new_id) {
                        c.names.insert(new_id.clone(), new_target.name.clone());
                    }
                }
                let content = new_target.root(&self.user_dir).is_dir().then(|| new_target.root(&self.user_dir));
                self.state.rename_mod(&old_id, &new_id, &new_target.name, content);
                if old_id != new_id {
                    if let Err(e) = snapshot::rename(&self.backup_dir, &old_target, &new_target) {
                        diagnostics::log!("patch", "Could not rename the merged patch backups: {e}");
                    }
                    if let Ok(mut dlc) = mods::load_order::DlcLoad::read(&self.user_dir)
                        && dlc.enabled_mods.iter().any(|id| id == &old_id)
                    {
                        for id in &mut dlc.enabled_mods {
                            if *id == old_id {
                                *id = new_id.clone();
                            }
                        }
                        if let Err(e) = mods::load_order::save(&self.user_dir, &self.backup_dir, &dlc.enabled_mods) {
                            diagnostics::log!("patch", "Could not update load order for renamed patch: {e}");
                        }
                    }
                }
            }
        }
        self.save_collections()?;
        self.recheck();
        self.open_patch();
        Ok(Some(to))
    }

    /// Makes `name` active and its mods the load order, saving what was
    /// there first. Unlike `switch_collection`, it doesn't return early
    /// when `name` is already active: the collection itself just changed.
    pub fn apply_collection(&mut self, name: &str) -> Result<String, String> {
        if self.state.dirty {
            self.save()?;
        }
        self.activate_collection(name)
    }

    /// Makes `name` active and its mods the load order without saving the
    /// current one first. For when the collection itself just changed
    /// (frozen copies, a merge): the load order before that change must not
    /// be written back into it.
    pub fn activate_collection(&mut self, name: &str) -> Result<String, String> {
        let previous = self.collections.active.clone();
        self.collections.active = name.to_owned();
        let mods = self.collections.active().mods.clone();
        let missing = if previous != name {
            self.state.switch_history(&previous, name);
            self.state.replace_enabled_ids(&mods)
        } else {
            self.state.set_enabled_ids(&mods)
        };
        self.save_collections()?;
        let saved = self.save()?;
        self.recheck();
        self.open_patch();
        Ok(if missing.is_empty() {
            saved
        } else {
            tnf!(
                "{count} mod in this collection isn't installed; it keeps its place for when it's back",
                "{count} mods in this collection aren't installed; they keep their place for when they're back",
                count = missing.len()
            )
        })
    }

    /// Takes a mod that isn't installed out of the active collection.
    pub fn forget_mod(&mut self, id: &str) {
        let active = self.collections.active.clone();
        if let Some(c) = self.collections.get_mut(&active) {
            c.mods.retain(|m| m != id);
            c.names.remove(id);
        }
    }
}

fn launch_through_steam(resume: bool) -> Result<String, String> {
    let id = steam::STELLARIS_APP_ID;
    let uri = if resume {
        format!("steam://run/{id}//{}/", game::CONTINUE)
    } else {
        format!("steam://rungameid/{id}")
    };
    #[cfg(unix)]
    {
        if platform::is_flatpak()
            && std::process::Command::new("flatpak-spawn")
                .args(["--host", "sh", "-c", "command -v steam >/dev/null 2>&1"])
                .status()
                .is_ok_and(|s| s.success())
        {
            let mut cmd = std::process::Command::new("flatpak-spawn");
            cmd.args(["--host", "steam", &uri])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut child = cmd.spawn().map_err(|err| tf!("Could not start Stellaris: {error}", error = err))?;
            std::thread::spawn(move || drop(child.wait()));
            return Ok(t!("Starting Stellaris through Steam…"));
        }
        if let Some(steam) = platform::find_program("steam") {
            platform::spawn_detached(&steam, &[std::ffi::OsString::from(&uri)]).map_err(|err| tf!("Could not start Stellaris: {error}", error = err))?;
            return Ok(t!("Starting Stellaris through Steam…"));
        }
    }
    platform::open(&uri).map_err(|err| tf!("Could not start Stellaris: {error}", error = err))?;
    Ok(t!("Starting Stellaris through Steam…"))
}

/// Where a patch is after a move that failed.
#[derive(Debug, PartialEq, Eq)]
enum Whereabouts {
    Old,
    New,
    /// Copied across drives, but the old folder couldn't be deleted.
    Both,
    Neither,
}

fn whereabouts(user_dir: &std::path::Path, from: &Target, to: &Target) -> Whereabouts {
    match (patch::holds_patch(&from.root(user_dir)), patch::holds_patch(&to.root(user_dir))) {
        (true, false) => Whereabouts::Old,
        (false, true) => Whereabouts::New,
        (true, true) => Whereabouts::Both,
        (false, false) => Whereabouts::Neither,
    }
}

/// A collection with no installed mods has nothing to restore.
fn drifted(saved: &[String], current: &[String]) -> bool {
    !saved.is_empty() && saved != current
}

fn preview_names(names: &[String]) -> String {
    match names {
        [first, second, third, rest @ ..] if !rest.is_empty() => tf!(
            "{first}, {second}, {third} and {count} more",
            first = first,
            second = second,
            third = third,
            count = rest.len()
        ),
        _ => names.join(", "),
    }
}

/// What a reload found, for the status line: "2 new mods: A, B · 1 updated: C · D was removed".
fn reload_summary(added: &[String], updated: &[String], removed: &[String], restored: &[String]) -> String {
    let mut parts = Vec::new();
    if !added.is_empty() {
        parts.push(tnf!(
            "{count} new mod: {names}",
            "{count} new mods: {names}",
            count = added.len(),
            names = preview_names(added)
        ));
    }
    if !updated.is_empty() {
        parts.push(tf!("{count} updated: {names}", count = updated.len(), names = preview_names(updated)));
    }
    match removed {
        [] => {}
        [only] => parts.push(tf!("{name} was removed", name = only.as_str())),
        _ => parts.push(tf!("{count} mods were removed: {names}", count = removed.len(), names = preview_names(removed))),
    }
    if !restored.is_empty() {
        parts.push(tf!("back in the load order: {names}", names = preview_names(restored)));
    }
    if parts.is_empty() {
        t!("Mods reloaded, none added or removed")
    } else {
        parts.join(" · ")
    }
}

/// The settings, and the problem to show if they couldn't be read. A file
/// that can't be read is kept aside, so the next save can't replace it
/// with defaults.
fn load_settings(path: &Path) -> (Settings, Option<String>) {
    let (settings, problem) = Settings::load_checked(path);
    if let Some(problem) = &problem {
        diagnostics::log!("app", "{problem}");
    }
    (settings, problem)
}

/// The collections file, or a first collection holding the current load
/// order. An unreadable file is set aside rather than overwritten.
fn load_collections(state: &State) -> Collections {
    let path = collections::path();
    match Collections::load(&path) {
        Ok(Some(c)) => c,
        Ok(None) => {
            for fallback in collection_fallbacks(&path) {
                if let Ok(Some(c)) = Collections::load(&fallback) {
                    diagnostics::log!("app", "Migrated collections from {}", fallback.display());
                    if let Err(e) = c.save(&path) {
                        diagnostics::log!("app", "Could not save migrated collections: {e}");
                    }
                    return c;
                }
            }
            let c = Collections::starting_with(state.enabled_ids());
            if let Err(e) = c.save(&path) {
                diagnostics::log!("app", "Could not save collections: {e}");
            }
            c
        }
        Err(e) => {
            diagnostics::log!("app", "Could not read collections ({e}); keeping the file aside");
            let _ = platform::rename(&path, path.with_extension("json.unreadable"));
            Collections::starting_with(state.enabled_ids())
        }
    }
}

fn collection_fallbacks(primary: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let private = platform::private_data_dir().join("collections.json");
    if private != primary {
        candidates.push(private);
    }
    #[cfg(target_os = "linux")]
    if !platform::is_flatpak() {
        let flatpak = platform::home_dir().join(".var/app/io.github.dukko.DrukhalManager/data/DrukhalManager/collections.json");
        if flatpak != primary && !candidates.contains(&flatpak) {
            candidates.push(flatpak);
        }
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;
    use drukhal_core::merge::ai::Provider;

    fn answer(provider: Provider, key_in_keyring: bool) -> Keyring {
        Keyring {
            settings: Settings {
                provider,
                key_in_keyring,
                ..Default::default()
            },
            moved: false,
            moved_steam_key: None,
        }
    }

    #[test]
    fn a_saved_ai_key_is_applied_at_startup() {
        let mut library = library_in(&std::env::temp_dir());
        assert!(library.settings.ready_provider().is_none(), "settings.json has no key");
        library.apply_keyring(answer(Provider::claude("from-keyring"), true));
        assert!(library.settings.key_in_keyring);
        assert_eq!(library.settings.ready_provider(), Some(Provider::claude("from-keyring")));
    }

    #[test]
    fn a_late_keyring_answer_keeps_a_provider_chosen_in_preferences() {
        let mut library = library_in(&std::env::temp_dir());
        library.settings.provider = drukhal_core::settings::openrouter();
        library.apply_keyring(answer(Provider::claude("old-key"), true));
        assert_eq!(library.settings.provider, drukhal_core::settings::openrouter(), "the user's choice wins");
    }

    #[test]
    fn apply_keyring_preserves_edited_model_on_same_origin_and_isolates_origins() {
        use drukhal_core::merge::ai::OpenAiApi;
        let mut library = library_in(&std::env::temp_dir());
        library.settings.provider = Provider::OpenAiCompatible {
            base_url: "https://openrouter.ai/api/v1".into(),
            model: "edited/model".into(),
            api_key: String::new(),
            api: OpenAiApi::ChatCompletions,
        };
        library.apply_keyring(answer(
            Provider::OpenAiCompatible {
                base_url: "https://OPENROUTER.AI:443/api/v1".into(),
                model: "stale/model".into(),
                api_key: "secret-or-key".into(),
                api: OpenAiApi::ChatCompletions,
            },
            true,
        ));
        assert_eq!(
            library.settings.provider,
            Provider::OpenAiCompatible {
                base_url: "https://openrouter.ai/api/v1".into(),
                model: "edited/model".into(),
                api_key: "secret-or-key".into(),
                api: OpenAiApi::ChatCompletions,
            }
        );

        let mut switched = library_in(&std::env::temp_dir());
        switched.settings.provider = Provider::OpenAiCompatible {
            base_url: "https://api.example.com/v1".into(),
            model: "m".into(),
            api_key: String::new(),
            api: OpenAiApi::ChatCompletions,
        };
        switched.apply_keyring(answer(
            Provider::OpenAiCompatible {
                base_url: "https://openrouter.ai/api/v1".into(),
                model: "m".into(),
                api_key: "or-key".into(),
                api: OpenAiApi::ChatCompletions,
            },
            true,
        ));
        assert!(switched.settings.ready_provider().is_some());
        assert_eq!(
            drukhal_core::settings::api_key_mut(&mut switched.settings.provider),
            "",
            "must not apply OpenRouter keyring token after switching origin"
        );
        assert!(!switched.settings.key_in_keyring);
    }

    #[test]
    fn apply_keyring_ignores_empty_keyring_result() {
        let mut library = library_in(&std::env::temp_dir());
        library.apply_keyring(answer(Provider::claude(""), true));
        assert!(!library.settings.key_in_keyring);
        assert!(library.settings.ready_provider().is_none());
    }

    #[test]
    fn a_moved_steam_key_is_cleared_only_if_still_unchanged() {
        let mut library = library_in(&std::env::temp_dir());
        library.settings.steam_key = "old".into();
        let mut found = answer(Settings::default().provider, true);
        found.moved_steam_key = Some("old".into());
        library.apply_keyring(found);
        assert!(library.settings.steam_key.is_empty());

        let mut library = library_in(&std::env::temp_dir());
        library.settings.steam_key = "new".into();
        let mut found = answer(Settings::default().provider, true);
        found.moved_steam_key = Some("old".into());
        library.apply_keyring(found);
        assert_eq!(library.settings.steam_key, "new");
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_broken_settings_file_survives_the_next_save() {
        let dir = std::env::temp_dir().join(format!("drukhal-library-broken-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let broken = r#"{"provider":"a newer build's value"#;
        std::fs::write(&path, broken).unwrap();

        // What start-up does with the settings.
        let (settings, problem) = load_settings(&path);
        assert!(problem.is_some(), "the problem is reported to the user");

        // An ordinary save, as changing any preference makes.
        settings.save(&path).unwrap();

        // The old file is still there, with what it held: the defaults
        // never replaced it.
        let kept = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("settings.json.unreadable-"))
            .expect("the broken file was kept aside");
        assert_eq!(std::fs::read_to_string(kept.path()).unwrap(), broken, "the old file's content survives");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn saving_settings_writes_to_the_librarys_own_settings_file() {
        let root = std::env::temp_dir().join(format!("drukhal-library-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut library = library_in(&root);
        library.settings.ignored.insert("file:a.txt".to_owned());

        library.save_settings().unwrap();

        assert_eq!(Settings::load(&root.join("settings.json")).ignored, ["file:a.txt".to_owned()].into());
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn library_in(root: &std::path::Path) -> Library {
        Library {
            user_dir: root.join("user"),
            backup_dir: root.join("backups"),
            collections_path: root.join("collections.json"),
            settings_path: root.join("settings.json"),
            game: None,
            settings: Settings::default(),
            collections: Collections::starting_with(Vec::new()),
            state: State::new(Vec::new()),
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

    fn with_patch(name: &str) -> (std::path::PathBuf, Library) {
        let root = std::env::temp_dir().join(format!("drukhal-library-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("user").join("mod")).unwrap();
        let mut library = library_in(&root);
        let target = Target::new("drukhal_patch_test", "Test");
        let mut opened = Patch::open(&library.user_dir, &target).unwrap();
        opened
            .save(&library.user_dir, None, "common/buildings", "lab", "lab = { cost = 1 }", vec![])
            .unwrap();
        library.patch = Some(opened);
        (root, library)
    }

    #[test]
    fn nothing_writes_the_patch_while_it_moves_and_the_old_folder_stays_gone() {
        let (root, mut library) = with_patch("moving");
        let old = library.patch.as_ref().unwrap().target().root(&library.user_dir);
        std::fs::remove_dir_all(&old).unwrap();
        library.patch = None;
        library.set_moving_patch(true);

        let saved = library.save_merge("common/buildings", "farm", "farm = {}", vec![]);
        let file = library.save_file_merge("gfx/a.txt", b"a", vec![]);
        let removed = library.remove_merge(Some(&("common/buildings".to_owned(), "lab".to_owned())), "");
        let backed_up = library.backup_patch("test");

        let moving = "The merged patch is moving…";
        assert_eq!(
            (saved.unwrap_err(), file.unwrap_err(), removed.unwrap_err(), backed_up.unwrap_err()),
            (moving.to_owned(), moving.to_owned(), moving.to_owned(), moving.to_owned())
        );
        assert!(!old.exists(), "the patch must not reappear at the old path");
        assert!(library.patch.is_none());
        library.set_moving_patch(false);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_merge_with_inline_scripts_writes_nothing_while_the_patch_moves() {
        let (root, mut library) = with_patch("moving-scripts");
        let root_of_patch = library.patch.as_ref().unwrap().target().root(&library.user_dir);
        library.set_moving_patch(true);
        let script = MergedScript {
            name: "MECR/lab_cost".into(),
            script: "cost = 2\n".into(),
            prints: Vec::new(),
        };

        let saved = library.save_merge_with_scripts("common/buildings", "farm", "farm = {}", vec![], &[script]);

        assert_eq!(saved.unwrap_err(), "The merged patch is moving…");
        assert!(!root_of_patch.join("common/inline_scripts/MECR/lab_cost.txt").exists());
        assert!(!library.merged("common/buildings", "farm"));
        library.set_moving_patch(false);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removing_a_merge_backs_the_patch_up_first() {
        let (root, mut library) = with_patch("remove");
        let target = library.patch.as_ref().unwrap().target().clone();

        library.remove_merge(Some(&("common/buildings".to_owned(), "lab".to_owned())), "").unwrap();

        let backups = snapshot::list(&library.backup_dir, &target);
        assert_eq!(backups.len(), 1);
        assert_eq!((backups[0].reason.as_str(), backups[0].merges), (snapshot::BEFORE_REMOVING, 1));
        assert!(!library.merged("common/buildings", "lab"));
        std::fs::remove_dir_all(root).unwrap();
    }

    fn lab_stale() -> patch::Stale {
        patch::Stale {
            object: Some(("common/buildings".to_owned(), "lab".to_owned())),
            path: String::new(),
            reasons: Vec::new(),
            untracked: false,
            base_game: false,
            content: false,
            unmerged: false,
            pick: None,
        }
    }

    #[test]
    fn removing_several_merges_takes_one_backup_and_reports_the_count() {
        let (root, mut library) = with_patch("remove-several");
        let target = library.patch.as_ref().unwrap().target().clone();
        let user_dir = library.user_dir.clone();
        library
            .patch
            .as_mut()
            .unwrap()
            .save(&user_dir, None, "common/buildings", "farm", "farm = { cost = 2 }", vec![])
            .unwrap();
        let farm = patch::Stale {
            object: Some(("common/buildings".to_owned(), "farm".to_owned())),
            ..lab_stale()
        };

        let message = library.remove_merges(&[lab_stale(), farm]).unwrap();

        assert_eq!(message, "Removed 2 merges from the patch");
        assert_eq!(snapshot::list(&library.backup_dir, &target).len(), 1);
        assert!(!library.merged("common/buildings", "lab") && !library.merged("common/buildings", "farm"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removing_all_merges_clears_objects_and_files_with_one_backup() {
        let (root, mut library) = with_patch("remove-all");
        let target = library.patch.as_ref().unwrap().target().clone();
        let user_dir = library.user_dir.clone();
        library
            .patch
            .as_mut()
            .unwrap()
            .save_file(&user_dir, None, "gfx/test.dds", b"dds", vec![])
            .unwrap();

        let message = library.remove_all_merges().unwrap();

        assert_eq!(message, "Removed 2 merges from the patch");
        assert_eq!(snapshot::list(&library.backup_dir, &target).len(), 1);
        let patch = library.patch.as_ref().unwrap();
        assert!(patch.merges().is_empty() && patch.files().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restoring_latest_backup_brings_back_removed_merges() {
        let (root, mut library) = with_patch("restore-latest");
        library.remove_all_merges().unwrap();
        assert!(library.patch.as_ref().unwrap().merges().is_empty());

        let message = library.restore_latest_backup().unwrap();

        assert_eq!(message, "Restored the merged patch from the last backup");
        assert!(library.merged("common/buildings", "lab"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removing_nothing_says_the_merges_changed() {
        let (root, mut library) = with_patch("remove-nothing");

        let error = library.remove_merges(&[]).unwrap_err();

        assert_eq!(error, "Nothing to remove: the merges changed since the last check");
        assert!(library.merged("common/buildings", "lab"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_merge_no_longer_outdated_is_left_out_of_a_bulk_action() {
        let (root, mut library) = with_patch("still-outdated");
        library.stale = vec![lab_stale()];

        let still = library.still_outdated(false);

        assert!(still.is_empty(), "the check found nothing outdated now");
        assert!(library.stale.iter().all(|s| s.untracked), "the check replaced the list");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bulk_actions_without_a_patch_fail_instead_of_reporting_success() {
        let mut library = library_in(&std::env::temp_dir());

        assert_eq!(
            library.keep_merges(&[(lab_stale(), Vec::new())]),
            Err("The merged patch couldn't be opened".to_owned())
        );
        assert_eq!(library.remove_merges(&[lab_stale()]), Err("The merged patch couldn't be opened".to_owned()));
        assert_eq!(library.update_picks(None), Err("The merged patch couldn't be opened".to_owned()));
    }

    #[test]
    fn keeping_merges_counts_those_kept_and_updating_with_no_picks_says_so() {
        let (root, mut library) = with_patch("keep");

        assert_eq!(library.keep_merges(&[(lab_stale(), Vec::new())]), Ok(1));
        assert_eq!(
            library.update_picks(None),
            Err("Nothing to update: the mods changed again since the last check".to_owned())
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_backup_leaves_the_merge_in_place() {
        let (root, mut library) = with_patch("failed");
        // A file where the backups folder must go: the snapshot can't be written.
        std::fs::write(&library.backup_dir, b"in the way").unwrap();

        let result = library.remove_merge(Some(&("common/buildings".to_owned(), "lab".to_owned())), "");

        assert!(
            result
                .unwrap_err()
                .starts_with("Could not back up the merged patch first, so nothing was changed")
        );
        assert!(library.merged("common/buildings", "lab"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_game_load_order_differing_from_the_collection_is_drift() {
        assert!(drifted(&ids(&["a", "b"]), &ids(&["b", "a"])));
        assert!(drifted(&ids(&["a", "b"]), &ids(&["a"])));
        assert!(!drifted(&ids(&["a", "b"]), &ids(&["a", "b"])));
    }

    #[test]
    fn an_empty_collection_is_never_drift() {
        assert!(!drifted(&[], &ids(&["a"])));
    }

    #[test]
    fn only_a_dirty_switch_to_another_collection_asks() {
        let mut library = library_in(&std::env::temp_dir());
        let other = library.collections.add("Other", Vec::new());
        let active = library.collections.active.clone();

        assert!(!library.switch_loses_changes(&other), "clean load order");
        library.state.dirty = true;
        assert!(library.switch_loses_changes(&other));
        assert!(!library.switch_loses_changes(&active), "same collection");
        assert!(!library.switch_loses_changes("Missing"), "unknown collection");
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|&n| n.to_owned()).collect()
    }

    #[test]
    fn a_reload_reports_added_updated_and_removed_mods() {
        assert_eq!(reload_summary(&[], &[], &[], &[]), "Mods reloaded, none added or removed");
        assert_eq!(reload_summary(&names(&["A", "B"]), &[], &[], &[]), "2 new mods: A, B");
        assert_eq!(reload_summary(&[], &names(&["C"]), &[], &[]), "1 updated: C");
        assert_eq!(reload_summary(&[], &[], &names(&["Giga"]), &[]), "Giga was removed");
        assert_eq!(
            reload_summary(&names(&["A", "B", "C", "D", "E"]), &names(&["F"]), &names(&["X", "Y"]), &names(&["Z"])),
            "5 new mods: A, B, C and 2 more · 1 updated: F · 2 mods were removed: X, Y · back in the load order: Z"
        );
    }

    #[test]
    fn moving_the_patch_needs_a_patch_and_somewhere_to_put_it() {
        let root = std::env::temp_dir().join(format!("drukhal-move-patch-{}", std::process::id()));
        let mut library = library_in(&root);
        // Given a folder here, so `patch_target` doesn't save the user's collections.
        let (target, _) = library.collections.patch_target(false, |_| false);

        let no_patch = library.plan_patch_move();
        assert_eq!(no_patch.unwrap_err(), "This collection has no merged patch yet");

        std::fs::create_dir_all(target.root(&library.user_dir)).unwrap();
        let no_folder = library.plan_patch_move();
        assert_eq!(no_folder.unwrap_err(), "Choose an Extra Mod Folder in Preferences → Game first");

        library.settings.game.extra_mod_dir = Some(root.join("extra"));
        let (from, to) = library.plan_patch_move().unwrap();
        assert_eq!((from.dir, to.dir), (None, Some(root.join("extra"))));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failed_move_leaves_the_patch_where_its_files_are() {
        let root = std::env::temp_dir().join(format!("drukhal-move-failed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let from = Target::new("drukhal_patch_x", "X");
        let to = from.clone().in_dir(Some(root.join("extra")));
        let user = root.join("user");
        std::fs::create_dir_all(from.root(&user)).unwrap();
        std::fs::create_dir_all(to.root(&user)).unwrap();

        assert_eq!(whereabouts(&user, &from, &to), Whereabouts::Neither);
        std::fs::write(from.root(&user).join("descriptor.mod"), "name=\"X\"").unwrap();
        assert_eq!(whereabouts(&user, &from, &to), Whereabouts::Old);
        std::fs::write(to.root(&user).join("drukhal_merges.json"), "{}").unwrap();
        assert_eq!(whereabouts(&user, &from, &to), Whereabouts::Both);
        std::fs::remove_file(from.root(&user).join("descriptor.mod")).unwrap();
        assert_eq!(whereabouts(&user, &from, &to), Whereabouts::New);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_finished_move_is_recorded_for_the_collection_that_moved_not_the_active_one() {
        let mut library = library_in(&std::env::temp_dir());
        let other = library.collections.add("Other", Vec::new());
        let active = library.collections.active.clone();
        let target = Target::new("drukhal_patch_other", "Other").in_dir(Some(PathBuf::from("/extra")));

        library.set_patch_dir(&other, &target);

        assert_eq!(library.collections.get(&other).unwrap().patch_dir, Some(PathBuf::from("/extra")));
        assert_eq!(library.collections.get(&active).unwrap().patch_dir, None);
    }

    #[test]
    fn renaming_a_collection_renames_its_patch_mod_immediately() {
        let (root, mut library) = with_patch("rename-patch");
        let active = library.collections.active.clone();
        library.collections.get_mut(&active).unwrap().patch = Some("drukhal_patch_test".to_owned());
        let old_target = library.patch_target();
        library.collections.get_mut(&active).unwrap().mods.push(old_target.id());
        mods::load_order::save(&library.user_dir, &library.backup_dir, &[old_target.id()]).unwrap();
        snapshot::take(&library.user_dir, &old_target, &library.backup_dir, "test").unwrap();
        library.state = State::new(vec![Mod {
            id: old_target.id(),
            descriptor: mods::Descriptor {
                name: old_target.name.clone(),
                ..Default::default()
            },
            content: Some(old_target.root(&library.user_dir)),
            source: mods::Source::Local,
            load_position: Some(0),
            error: None,
            steam: None,
            requires: Vec::new(),
        }]);

        let renamed = library.rename_collection("Ironman").unwrap();

        let new_target = library.patch_target();
        assert_eq!(renamed.as_deref(), Some("Ironman"));
        assert_eq!(new_target.folder, "drukhal_patch_ironman");
        assert_eq!(library.collections.active().patch.as_deref(), Some("drukhal_patch_ironman"));
        assert_eq!(library.collections.active().mods, [new_target.id()]);
        assert_eq!(library.patch.as_ref().unwrap().target().name, "Ironman (Patch)");
        assert_eq!(library.patch.as_ref().unwrap().target().folder, "drukhal_patch_ironman");
        assert_eq!(library.state.mods[0].id, new_target.id());
        assert_eq!(library.state.mods[0].descriptor.name, "Ironman (Patch)");
        assert_eq!(library.state.mods[0].content.as_deref(), Some(new_target.root(&library.user_dir).as_path()));
        assert!(!old_target.root(&library.user_dir).exists());
        assert!(!library.user_dir.join(old_target.id()).exists());
        let inner = std::fs::read_to_string(new_target.root(&library.user_dir).join("descriptor.mod")).unwrap();
        let outer = std::fs::read_to_string(library.user_dir.join(new_target.id())).unwrap();
        assert!(inner.contains("name=\"Ironman (Patch)\""), "inner descriptor: {inner}");
        assert!(outer.contains("name=\"Ironman (Patch)\""), "outer descriptor: {outer}");
        assert!(outer.contains("drukhal_patch_ironman"), "outer path: {outer}");
        let dlc = mods::load_order::DlcLoad::read(&library.user_dir).unwrap();
        assert_eq!(dlc.enabled_mods, [new_target.id()]);
        assert_eq!(snapshot::list(&library.backup_dir, &new_target).len(), 1);
        assert!(snapshot::list(&library.backup_dir, &old_target).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ignore_prints_lifecycle_across_ignore_unignore_restore_and_merge() {
        let (root, mut library) = with_patch("ignore-prints");
        let obj_key = drukhal_core::merge::scan::object_key("common/buildings", "farm");
        let file_key = drukhal_core::merge::scan::file_key("gfx/icon.dds");
        let print = Print {
            mod_id: "mod/a.mod".into(),
            name: "Mod A".into(),
            file: "gfx/icon.dds".into(),
            hash: "1234".into(),
        };

        library.ignore_with_prints(obj_key.clone(), vec![print.clone()]).unwrap();
        library.ignore_with_prints(file_key.clone(), vec![print.clone()]).unwrap();
        let on_disk = Settings::load(&library.settings_path);
        assert!(on_disk.ignored.contains(&obj_key));
        assert!(on_disk.ignored.contains(&file_key));
        assert_eq!(on_disk.ignored_prints.get(&obj_key), Some(&vec![print.clone()]));
        assert_eq!(on_disk.ignored_prints.get(&file_key), Some(&vec![print.clone()]));

        // Saving a merge clears both `ignored` and `ignored_prints` for that conflict.
        library.save_merge("common/buildings", "farm", "farm = { cost = 1 }", vec![]).unwrap();
        assert!(!library.settings.ignored.contains(&obj_key));
        assert!(!library.settings.ignored_prints.contains_key(&obj_key));
        assert!(library.settings.ignored.contains(&file_key));

        library.save_file_merge("gfx/icon.dds", b"bytes", vec![]).unwrap();
        assert!(!library.settings.ignored.contains(&file_key));
        assert!(!library.settings.ignored_prints.contains_key(&file_key));

        // Unignore and restore_all_ignored also clear `ignored_prints`.
        library.ignore_with_prints(obj_key.clone(), vec![print.clone()]).unwrap();
        library.ignore_with_prints(file_key.clone(), vec![print]).unwrap();
        library.unignore(Some(&obj_key), None).unwrap();
        assert!(!library.settings.ignored_prints.contains_key(&obj_key));
        assert!(library.settings.ignored_prints.contains_key(&file_key));

        library.settings.ignored.insert("script-check:finding:id:file.txt:1:missing_loc".to_owned());
        let behind_key = crate::behind_view::ack_key("common/buildings", "farm");
        let behind_print = Print::new(drukhal_core::merge::patch::VANILLA, "Vanilla", "common/buildings/b.txt", "farm = {}");
        library.ignore_with_prints(behind_key.clone(), vec![behind_print.clone()]).unwrap();
        library.restore_all_ignored().unwrap();
        assert_eq!(library.settings.ignored.len(), 2);
        assert!(library.settings.ignored.contains("script-check:finding:id:file.txt:1:missing_loc"));
        assert!(library.settings.ignored.contains(&behind_key));
        assert_eq!(library.settings.ignored_prints.get(&behind_key), Some(&vec![behind_print]));

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn pin_patch_last_and_fix_patch_prefixes_update_state_and_files() {
        let (root, mut library) = with_patch("health-helpers");
        let patch_target = library.patch_target();
        let patch_root = patch_target.root(&library.user_dir);

        // Save a valid merge first so patch exists on disk and in load order.
        library.save_merge("events", "ev.1", "country_event = { id = ev.1 }", vec![]).unwrap();
        // Add another enabled mod after the patch to simulate out-of-order placement.
        library.state.mods.push(Mod {
            id: "mod/late.mod".into(),
            descriptor: mods::Descriptor {
                name: "Late Mod".into(),
                ..Default::default()
            },
            content: Some(root.join("late")),
            source: mods::Source::Local,
            load_position: None,
            error: None,
            steam: None,
            requires: Vec::new(),
        });
        let late_idx = library.state.mods.len() - 1;
        library.state.enabled.push(late_idx);
        assert_eq!(library.state.enabled.last().copied(), Some(late_idx));

        library.pin_patch_last().unwrap();
        assert_eq!(library.state.mods[*library.state.enabled.last().unwrap()].id, patch_target.id());

        // Create an untracked misplaced FIOS file and fix it with backup.
        std::fs::create_dir_all(patch_root.join("events")).unwrap();
        std::fs::write(patch_root.join("events/伞伞伞_drukhal_bad.txt"), "country_event = { id = ev.9 }\n").unwrap();
        let fixed = library.fix_patch_prefixes().unwrap();
        assert_eq!(fixed, 1);
        assert!(patch_root.join("events/!!!!!!_drukhal_bad.txt").is_file());
        assert!(!patch_root.join("events/伞伞伞_drukhal_bad.txt").exists());
        assert!(!snapshot::list(&library.backup_dir, &patch_target).is_empty());

        let ctx = library.validation_context();
        assert_eq!(ctx.load_order.as_deref(), Some(&["mod/late.mod".to_owned()][..]));

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn open_patch_repairs_legacy_linux_outer_descriptor_in_proton_prefix() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("drukhal-library-proton-patch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pfx = root.join("SteamLibrary/steamapps/compatdata/281990/pfx");
        let user = pfx.join("drive_c/users/steamuser/Documents/Paradox Interactive/Stellaris");
        std::fs::create_dir_all(user.join("mod")).unwrap();
        std::fs::create_dir_all(pfx.join("dosdevices")).unwrap();
        symlink("../drive_c", pfx.join("dosdevices/c:")).unwrap();

        let mut library = library_in(&root);
        library.user_dir = user.clone();
        let active = library.collections.active.clone();
        library.collections.get_mut(&active).unwrap().patch = Some("drukhal_patch_test".to_owned());
        let target = library.patch_target();

        let mut opened = Patch::open(&user, &target).unwrap();
        opened.save(&user, None, "common/buildings", "lab", "lab = { cost = 1 }", vec![]).unwrap();
        drop(opened);

        let broken_path = target.root(&user);
        std::fs::write(
            user.join(target.id()),
            format!("name=\"{}\"\npath=\"{}\"\n", target.name, broken_path.display()),
        )
        .unwrap();
        library.state = State::new(vec![Mod {
            id: target.id(),
            descriptor: mods::Descriptor {
                name: target.name.clone(),
                path: Some(broken_path.to_string_lossy().into_owned()),
                ..Default::default()
            },
            content: Some(broken_path.clone()),
            source: mods::Source::Local,
            load_position: Some(0),
            error: Some("broken".into()),
            steam: None,
            requires: Vec::new(),
        }]);

        library.open_patch();

        let outer = std::fs::read_to_string(user.join(target.id())).unwrap();
        assert!(outer.contains("path=\"mod/drukhal_patch_test\""), "{outer}");
        assert_eq!(library.state.mods[0].descriptor.path.as_deref(), Some("mod/drukhal_patch_test"));
        assert_eq!(library.state.mods[0].content.as_deref(), Some(broken_path.as_path()));
        assert_eq!(library.state.mods[0].error, None);

        std::fs::remove_dir_all(&root).unwrap();
    }
}
