//! What the app works on: the game, the installed mods, the load order
//! and the collections, loaded at start-up the way the GTK version did,
//! and the steps that change them on disk (saving, switching collection,
//! launching). UI-free; the views only read it and call these.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::SystemTime;

use drukhal_core::load_order_state::State;
use drukhal_core::merge::patch::{self, Patch, Print, Target};
use drukhal_core::merge::snapshot;
use drukhal_core::mods::collections::{self, Collection, Collections};
use drukhal_core::mods::last_session::{self, LastSession};
use drukhal_core::mods::{self, Mod, archive, checks, saves};
use drukhal_core::paradox::{error_log, game, launcher_db, session, steam};
use drukhal_core::settings::{self, Settings};
use drukhal_core::{diagnostics, platform};

pub struct Library {
    pub user_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub game: Option<game::GameInstall>,
    pub settings: Settings,
    pub collections: Collections,
    pub state: State,
    /// Why the mods couldn't be read, if they couldn't.
    pub error: Option<String>,
    /// Each mod's problems (outdated, a requirement off or missing), by
    /// index into `state.mods`, for the current load order.
    pub issues: HashMap<usize, Vec<checks::Issue>>,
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
}

impl Library {
    /// Finds the game and the mods, and reads the load order and the
    /// collections. Blocking: a few hundred small files.
    pub fn load() -> Self {
        let home = platform::home_dir();
        let settings = Settings::load(&settings::path());
        let options = &settings.game;
        let user_dir = options.data_dir.clone().unwrap_or_else(steam::stellaris_user_dir);
        let workshop_dirs = steam::workshop_dirs(&home, steam::STELLARIS_APP_ID);
        // Mods subscribed or updated since the Paradox Launcher last ran.
        for error in mods::sync::sync(&user_dir, &workshop_dirs).errors {
            diagnostics::log!("mods", "{error}");
        }
        for error in mods::extra::link(&user_dir, options.extra_mod_dir.as_deref()).errors {
            diagnostics::log!("mods", "{error}");
        }
        let game = match &options.executable {
            Some(exe) => game::from_executable(exe).ok(),
            None => game::find(&steam::library_folders(&home)),
        };
        let (found, error) = match mods::discover(&user_dir, &workshop_dirs) {
            Ok(found) => (found, None),
            Err(e) => {
                diagnostics::log!("app", "Could not read the mods: {e}");
                (Vec::new(), Some(e.to_string()))
            }
        };
        diagnostics::log!("app", "{} mods found; game {}", found.len(), game.as_ref().and_then(|g| g.version.as_deref()).unwrap_or("not found"));
        let mut state = State::new(found);
        // What the mods' Workshop pages say they need, from the last fetch.
        let requirements = mods::requirements::Cache::load(&mods::requirements::Cache::path());
        requirements.apply(&mut state.mods, &settings.ignored_requirements);
        let collections = load_collections(&state);
        let mut library = Self {
            user_dir,
            backup_dir: platform::data_dir().join("backups"),
            game,
            settings,
            collections,
            state,
            error,
            issues: HashMap::new(),
            patch: None,
            stale: Vec::new(),
            analysis: None,
            last_session: LastSession::load(&last_session::path()),
            saves: 0,
        };
        library.recheck();
        library.open_patch();
        library
    }

    /// Works the mods' problems out again, after the load order changed.
    pub fn recheck(&mut self) {
        let version = self.game.as_ref().and_then(|g| g.version.as_deref());
        drukhal_core::merge::modernize::set_game_version(version);
        self.issues = checks::check(&self.state.mods, &self.state.enabled, version);
    }

    pub fn game_version(&self) -> Option<&str> {
        self.game.as_ref().and_then(|g| g.version.as_deref())
    }

    /// Saves the load order to the game's `dlc_load.json`, the active
    /// collection, and the Paradox Launcher's playset. Returns what to
    /// tell the player.
    pub fn save(&mut self) -> Result<String, String> {
        let ids = self.state.enabled_ids();
        mods::load_order::save(&self.user_dir, &self.backup_dir, &ids).map_err(|e| tf!("Could not save load order: {error}", error = e))?;
        let active = self.collections.active.clone();
        if let Some(c) = self.collections.get_mut(&active) {
            c.update(ids, &self.state.mods);
        }
        if let Err(e) = self.collections.save(&collections::path()) {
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
                    tags: m.descriptor.tags.clone(),
                    supported_version: m.descriptor.game_version().to_owned(),
                }
            })
            .collect();
        let name = collections::playset_name(&self.collections.active);
        match launcher_db::sync(&self.user_dir, &self.backup_dir, &name, &playset) {
            Ok(None) => t!("Load order saved"),
            Ok(Some(synced)) if synced.missing.is_empty() => tf!("Load order saved and set as the “{playset}” playset in the Paradox Launcher", playset = name),
            Ok(Some(synced)) => tnf!(
                "Load order saved. The Paradox Launcher doesn't know {count} mod yet",
                "Load order saved. The Paradox Launcher doesn't know {count} mods yet",
                count = synced.missing.len()
            ),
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
        self.collections.active = name.to_owned();
        let mods = self.collections.active().mods.clone();
        let missing = self.state.set_enabled_ids(&mods);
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

    /// Saves if needed and starts the game: through Steam in the Flatpak
    /// (which can't start it itself), else directly with the launch
    /// options from Preferences.
    pub fn launch(&mut self, resume: bool) -> Result<String, String> {
        let Some(game) = self.game.clone() else { return Err(t!("Stellaris wasn't found. Set where it is in Preferences.")) };
        if self.state.dirty {
            self.save()?;
        }
        diagnostics::log!("game", "Launching with {} enabled mods{}", self.state.enabled.len(), if resume { ", continuing the last save" } else { "" });
        if platform::is_flatpak() {
            let id = steam::STELLARIS_APP_ID;
            let uri = if resume { format!("steam://run/{id}//{}/", game::CONTINUE) } else { format!("steam://rungameid/{id}") };
            platform::open(&uri).map_err(|e| tf!("Could not start Stellaris: {error}", error = e))?;
            return Ok(t!("Starting Stellaris through Steam…"));
        }
        let mut extra = game::parse_launch_args(&self.settings.game.launch_args).map_err(|error| tf!("Check the game launch options in Preferences: {error}", error = error))?;
        if resume {
            extra.push(game::CONTINUE.to_owned());
        }
        let mut child = game.launch(&extra).map_err(|e| tf!("Could not start Stellaris: {error}", error = e))?;
        // Reaped when the game exits.
        std::thread::spawn(move || drop(child.wait()));
        Ok(t!("Starting Stellaris…"))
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
        let src = std::fs::read(error_log::path(&self.user_dir)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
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
        let names = self.state.enabled.iter().map(|&i| (self.state.mods[i].id.clone(), self.display_name(i).to_owned())).collect();
        saves::Played { empire: String::new(), date: String::new(), collection: self.collections.active.clone(), mods, names, at: 0 }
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
        self.state.enabled.iter().filter_map(|&i| self.state.mods[i].descriptor.remote_file_id).collect()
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

    /// Saves the collections as they are now.
    pub fn save_collections(&self) -> Result<(), String> {
        self.collections.save(&collections::path()).map_err(|e| tf!("Could not save collections: {error}", error = e))
    }

    pub fn game_dir(&self) -> Option<PathBuf> {
        self.game.as_ref().map(|g| g.dir.clone())
    }

    /// The active collection's merged patch, giving the collection one if
    /// it has none yet.
    pub fn patch_target(&mut self) -> Target {
        let user_dir = self.user_dir.clone();
        let legacy = Target::new(patch::LEGACY_FOLDER, "").root(&user_dir).is_dir();
        let (target, given) = self.collections.patch_target(legacy, |folder| user_dir.join("mod").join(folder).exists());
        if given && let Err(e) = self.collections.save(&collections::path()) {
            diagnostics::log!("patch", "Could not save collections: {e}");
        }
        target
    }

    /// Opens the active collection's patch, so the views know what's merged.
    pub fn open_patch(&mut self) {
        let target = self.patch_target();
        if self.patch.as_ref().is_some_and(|p| *p.target() == target) {
            return;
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
    fn stale_roots(&self) -> HashMap<String, PathBuf> {
        let mut roots: HashMap<String, PathBuf> =
            self.state.enabled.iter().filter_map(|&i| Some((self.state.mods[i].id.clone(), mods::archive::cached(self.state.mods[i].content.as_deref()?)?))).collect();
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
            a.report.defined.get(&(category.to_owned(), key.to_owned())).map(|defs| defs.iter().filter_map(|d| Some((a.ids.get(d.mod_position)?.clone(), a.name(d.mod_position).to_owned(), d.file.clone()))).collect()).unwrap_or_default()
        };
        let shippers = |path: &str| -> Vec<(String, String)> {
            let Some(a) = &analysis else { return Vec::new() };
            a.report.shippers.get(&path.to_lowercase()).map(|mods| mods.iter().filter_map(|(position, _)| Some((a.ids.get(*position)?.clone(), a.name(*position).to_owned()))).collect()).unwrap_or_default()
        };
        self.stale = match self.patch.as_mut() {
            Some(patch) => patch.check_with(&roots, version.as_deref(), &definitions, &shippers),
            None => Vec::new(),
        };
    }

    /// Copies the active collection's merged patch into its backups, for
    /// the caller to change it afterwards. When this fails nothing may be
    /// changed: the change couldn't be undone.
    pub fn backup_patch(&mut self, reason: &str) -> Result<(), String> {
        let target = match &self.patch {
            Some(patch) => patch.target().clone(),
            None => self.patch_target(),
        };
        snapshot::take(&self.user_dir, &target, &self.backup_dir, reason).map(drop).map_err(|e| tf!("Could not back up the merged patch first, so nothing was changed: {error}", error = e))
    }

    /// Takes a merge (object or file) out of the patch.
    pub fn remove_merge(&mut self, object: Option<&(String, String)>, path: &str) -> Result<String, String> {
        if self.patch.is_none() {
            return Err(t!("The merged patch couldn't be opened"));
        }
        self.backup_patch(snapshot::BEFORE_REMOVING)?;
        let patch = self.patch.as_mut().ok_or_else(|| t!("The merged patch couldn't be opened"))?;
        match object {
            Some((category, key)) => patch.remove(category, key),
            None => patch.remove_file(path),
        }
        .map_err(|e| tf!("Could not change the merged patch: {error}", error = e))?;
        self.check_stale();
        Ok(tf!("Removed {what} from the merged patch", what = object.map_or(path, |(_, k)| k.as_str())))
    }

    /// Replaces a picked version that its mod changed with the new one.
    pub fn update_pick(&mut self, stale: &patch::Stale) -> Result<String, String> {
        let roots = self.stale_roots();
        let version = self.game_version().map(str::to_owned);
        let user_dir = self.user_dir.clone();
        let patch = self.patch.as_mut().ok_or_else(|| t!("The merged patch couldn't be opened"))?;
        let picks: Vec<patch::Pick> = patch.picks_to_update(&roots).into_iter().filter(|p| p.matches(stale)).collect();
        if picks.is_empty() {
            return Err(t!("There's no newer version to take"));
        }
        self.backup_patch(snapshot::BEFORE_UPDATING_PICKS)?;
        let patch = self.patch.as_mut().ok_or_else(|| t!("The merged patch couldn't be opened"))?;
        patch.update_picks(&user_dir, version.as_deref(), picks).map_err(|e| tf!("Could not change the merged patch: {error}", error = e))?;
        self.check_stale();
        Ok(t!("Took the new version"))
    }

    /// Keeps a stale merge as it is: changes from now on are noticed
    /// again, against `prints` (what its sources hold now).
    pub fn keep_merge(&mut self, stale: &patch::Stale, prints: Vec<Print>) -> Result<String, String> {
        let version = self.game_version().map(str::to_owned);
        let patch = self.patch.as_mut().ok_or_else(|| t!("The merged patch couldn't be opened"))?;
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
        let patch = self.patch.as_mut().ok_or_else(|| t!("The merged patch couldn't be opened"))?;
        patch.save_for_game(&user_dir, version.as_deref(), game_dir.as_deref(), category, key, script, prints).map_err(|e| tf!("Could not save the merged patch: {error}", error = e))?;
        self.check_stale();
        self.patch_saved()
    }

    /// Saves a file, as one mod ships it, into the patch.
    pub fn save_file_merge(&mut self, path: &str, contents: &[u8], prints: Vec<Print>) -> Result<String, String> {
        self.open_patch();
        let version = self.game_version().map(str::to_owned);
        let user_dir = self.user_dir.clone();
        let patch = self.patch.as_mut().ok_or_else(|| t!("The merged patch couldn't be opened"))?;
        patch.save_file(&user_dir, version.as_deref(), path, contents, prints).map_err(|e| tf!("Could not save the merged patch: {error}", error = e))?;
        self.check_stale();
        self.patch_saved()
    }

    /// Makes sure the patch is in the load order, last, once it has
    /// content, and saves the load order if it had to be added.
    fn patch_saved(&mut self) -> Result<String, String> {
        let target = self.patch_target();
        let index = match self.state.mods.iter().position(|m| m.id == target.id()) {
            Some(i) => i,
            None => {
                let descriptor = std::fs::read_to_string(self.user_dir.join(target.id())).ok().and_then(|src| mods::Descriptor::parse(&src).ok()).unwrap_or_default();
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
        };
        if self.state.enabled.contains(&index) {
            return Ok(tf!("Saved to {name}", name = target.name.as_str()));
        }
        // Pinned to the end, like every change.
        self.state.set_enabled(index, true);
        self.save()?;
        self.recheck();
        Ok(tf!("Saved to {name}, which was added to the end of the load order", name = target.name.as_str()))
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

    /// Takes a key, or a rule line, out of what's ignored.
    pub fn unignore(&mut self, key: Option<&str>, rule: Option<&str>) -> Result<(), String> {
        if let Some(key) = key {
            self.settings.ignored.remove(key);
        }
        if let Some(rule) = rule {
            self.settings.ignore_rules = self.settings.ignore_rules.lines().filter(|l| l.trim() != rule.trim()).map(|l| format!("{l}\n")).collect();
        }
        self.save_settings()
    }

    pub fn save_settings(&self) -> Result<(), String> {
        self.settings.save(&settings::path()).map_err(|e| tf!("Could not save settings: {error}", error = e))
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
        Ok(reload_summary(&added, &removed, &restored))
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
        self.collections.active = name.to_owned();
        let mods = self.collections.active().mods.clone();
        let missing = self.state.set_enabled_ids(&mods);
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

/// A collection with no installed mods has nothing to restore.
fn drifted(saved: &[String], current: &[String]) -> bool {
    !saved.is_empty() && saved != current
}

/// What a reload found, for the status line: "2 new mods: A, B · 1 removed: C".
fn reload_summary(added: &[String], removed: &[String], restored: &[String]) -> String {
    let names = |names: &[String]| match names {
        [first, second, third, rest @ ..] if !rest.is_empty() => tf!("{first}, {second}, {third} and {count} more", first = first, second = second, third = third, count = rest.len()),
        _ => names.join(", "),
    };
    let mut parts = Vec::new();
    if !added.is_empty() {
        parts.push(tnf!("{count} new mod: {names}", "{count} new mods: {names}", count = added.len(), names = names(added)));
    }
    if !removed.is_empty() {
        parts.push(tnf!("{count} mod removed: {names}", "{count} mods removed: {names}", count = removed.len(), names = names(removed)));
    }
    if !restored.is_empty() {
        parts.push(tf!("back in the load order: {names}", names = names(restored)));
    }
    if parts.is_empty() { t!("Mods reloaded, none added or removed") } else { parts.join(" · ") }
}

/// The collections file, or a first collection holding the current load
/// order. An unreadable file is set aside rather than overwritten.
fn load_collections(state: &State) -> Collections {
    let path = collections::path();
    match Collections::load(&path) {
        Ok(Some(c)) => c,
        Ok(None) => {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn library_in(root: &std::path::Path) -> Library {
        Library {
            user_dir: root.join("user"),
            backup_dir: root.join("backups"),
            game: None,
            settings: Settings::default(),
            collections: Collections::starting_with(Vec::new()),
            state: State::new(Vec::new()),
            error: None,
            issues: HashMap::new(),
            patch: None,
            stale: Vec::new(),
            analysis: None,
            last_session: None,
            saves: 0,
        }
    }

    fn with_patch(name: &str) -> (std::path::PathBuf, Library) {
        let root = std::env::temp_dir().join(format!("drukhal-library-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("user").join("mod")).unwrap();
        let mut library = library_in(&root);
        let target = Target::new("drukhal_patch_test", "Test");
        let mut opened = Patch::open(&library.user_dir, &target).unwrap();
        opened.save(&library.user_dir, None, "common/buildings", "lab", "lab = { cost = 1 }", vec![]).unwrap();
        library.patch = Some(opened);
        (root, library)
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

    #[test]
    fn a_failed_backup_leaves_the_merge_in_place() {
        let (root, mut library) = with_patch("failed");
        // A file where the backups folder must go: the snapshot can't be written.
        std::fs::write(&library.backup_dir, b"in the way").unwrap();

        let result = library.remove_merge(Some(&("common/buildings".to_owned(), "lab".to_owned())), "");

        assert!(result.unwrap_err().starts_with("Could not back up the merged patch first, so nothing was changed"));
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
}
