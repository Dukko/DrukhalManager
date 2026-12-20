//! User preferences, stored as JSON in the config dir. API keys go in the
//! system keyring (see [`crate::secrets`]); only without one are they kept
//! in the file, which is created readable by the user only.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::merge::ai::{OPENROUTER_URL, Provider};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_provider")]
    pub provider: Provider,
    /// Conflicts the user chose to ignore, as keys from `conflicts_view`.
    #[serde(default)]
    pub ignored: std::collections::BTreeSet<String>,
    /// Fingerprints of ignored conflicts when they were set aside, by key in
    /// [`Self::ignored`], to notice when a mod update touches them later.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub ignored_prints: std::collections::BTreeMap<String, Vec<crate::merge::patch::Print>>,
    /// Rules that hide conflicts by path; see `merge::ignore_rules`.
    #[serde(default)]
    pub ignore_rules: String,
    /// How many objects Merge All merges at once, if not the provider's
    /// default.
    #[serde(default)]
    pub parallel_merges: Option<u32>,
    /// Shows conflicts between a mod and the mods it depends on, which are
    /// hidden by default since patches and submods are meant to override.
    #[serde(default)]
    pub show_dependency_conflicts: bool,
    #[serde(default)]
    pub game: GameOptions,
    #[serde(default)]
    pub updates: UpdateOptions,
    /// Smart Sort sections the user chose for mods, by descriptor id; see
    /// `mods::smart_sort::Category::key`.
    #[serde(default)]
    pub sort_categories: std::collections::BTreeMap<String, String>,
    /// Mods the user dragged or typed into place, by descriptor id: the id
    /// of the mod that was directly above, which Smart Sort keeps them
    /// below.
    #[serde(default)]
    pub placed_below: std::collections::BTreeMap<String, String>,
    /// Names the user gave mods, by descriptor id. They're only shown here:
    /// descriptors and exports keep the real name.
    #[serde(default)]
    pub aliases: std::collections::BTreeMap<String, String>,
    /// Notes the user wrote on mods, by descriptor id, such as why a mod
    /// sits where it does.
    #[serde(default)]
    pub notes: std::collections::BTreeMap<String, String>,
    /// How the Disabled list is ordered.
    #[serde(default)]
    pub disabled_order: DisabledOrder,
    /// The provider's API key lives in the keyring, so the file leaves it
    /// out.
    #[serde(skip)]
    pub key_in_keyring: bool,
    /// A Steam Web API key typed in Preferences, to store in the keyring;
    /// `None` when it wasn't changed. Never written to the file.
    #[serde(skip)]
    pub new_steam_key: Option<String>,
    /// The Steam Web API key, kept here only while there's no keyring to
    /// hold it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub steam_key: String,
    /// Workshop items the user said aren't really required, by id.
    #[serde(default)]
    pub ignored_requirements: std::collections::BTreeSet<u64>,
    /// Workshop items the user dismissed from the suggested compatibility
    /// patches, by id.
    #[serde(default)]
    pub dismissed_patches: std::collections::BTreeSet<u64>,
    /// Suggested patches not updated in this many weeks are hidden.
    #[serde(default = "default_patch_weeks")]
    pub patch_weeks: u32,
    /// The game version seen last time, to notice game updates.
    #[serde(default)]
    pub last_game_version: Option<String>,
    /// The external merge tool's command, with `{left}`, `{right}`,
    /// `{base}` and `{output}`; empty for none.
    #[serde(default)]
    pub merge_tool: String,
    /// How the AI is asked to work, added to every request. Starts as
    /// [`crate::merge::ai::DEFAULT_INSTRUCTIONS`]; empty sends none.
    #[serde(default = "default_ai_instructions")]
    pub ai_instructions: String,
    /// Hides the Smart Sort category headers in the load order.
    #[serde(default)]
    pub hide_category_headers: bool,
    /// Mods the user marked as working fine despite an older descriptor
    /// version, keyed by descriptor id -> game major.minor (e.g. `"4.1"`).
    /// Automatically expires when the game updates to a newer major.minor.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub fine_for_game: std::collections::BTreeMap<String, String>,
}

/// How the game is found and launched, as in Irony Mod Manager's Game
/// Options.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameOptions {
    /// Replaces the executable found in the Steam libraries.
    pub executable: Option<PathBuf>,
    /// Replaces `~/.local/share/Paradox Interactive/Stellaris`.
    pub data_dir: Option<PathBuf>,
    /// Steam launch-option syntax (`ENV=1 wrapper %command% args`); without
    /// `%command%`, game arguments added to those from `launcher-settings.json`.
    pub launch_args: String,
    /// Fix descriptors whose paths went stale before launching.
    pub refresh_descriptors: bool,
    pub close_after_launch: bool,
    /// The localisation languages the conflict scan reads, as the game's
    /// files name them; `None` for the game's own language.
    pub scan_languages: Option<Vec<String>>,
    /// Leaves localisation out of the conflict scan altogether.
    pub skip_localisation: bool,
    /// The name Merge into One Mod gives the merged mod, with `{Name}` for
    /// the collection's; `None` for `collection::DEFAULT_TEMPLATE`.
    pub merged_name: Option<String>,
    /// Merge into One Mod writes one zip instead of a folder.
    pub merge_to_zip: bool,
    /// Another folder to load mods from.
    pub extra_mod_dir: Option<PathBuf>,
    /// Merge into One Mod writes into `extra_mod_dir` instead of the game's
    /// mod folder.
    pub merge_to_extra: bool,
}

impl GameOptions {
    /// Where Merge into One Mod writes the merged mod.
    pub fn merge_dir(&self, user_dir: &Path) -> PathBuf {
        match &self.extra_mod_dir {
            Some(dir) if self.merge_to_extra => dir.clone(),
            _ => user_dir.join("mod"),
        }
    }
}

impl GameOptions {
    /// The languages the conflict scan reads: empty when localisation is
    /// skipped, else the chosen ones or the game's language.
    pub fn languages(&self, user_dir: &Path) -> std::collections::BTreeSet<String> {
        if self.skip_localisation {
            return Default::default();
        }
        match &self.scan_languages {
            Some(chosen) => chosen.iter().cloned().collect(),
            None => [game_language(user_dir)].into(),
        }
    }
}

/// The language the game is set to, from its `settings.txt`
/// (`language="l_english"`), or English.
pub fn game_language(user_dir: &Path) -> String {
    std::fs::read_to_string(user_dir.join("settings.txt"))
        .ok()
        .and_then(|src| {
            src.lines().find_map(|line| {
                let value = line.trim().strip_prefix("language")?.trim_start().strip_prefix('=')?;
                let value = value.trim().trim_matches('"').strip_prefix("l_")?;
                crate::merge::conflicts::LANGUAGES
                    .iter()
                    .find(|(id, _)| *id == value)
                    .map(|(id, _)| id.to_string())
            })
        })
        .unwrap_or_else(|| "english".to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateOptions {
    /// On by default only in the Flatpak, where Flatpak itself is asked;
    /// native packages get updates from the package manager.
    pub check_at_startup: bool,
    /// A release the user chose not to be told about again.
    pub skipped_version: Option<String>,
    /// Also offers test versions (betas and release candidates).
    #[serde(default)]
    pub prereleases: bool,
}

impl Default for UpdateOptions {
    fn default() -> Self {
        Self {
            check_at_startup: crate::platform::is_flatpak(),
            skipped_version: None,
            prereleases: false,
        }
    }
}

/// The most merges Merge All runs at once.
pub const MAX_PARALLEL: u32 = 8;

/// Merges at once unless chosen: one for Claude, whose rate limits are
/// tight for long requests, a few for other providers.
pub fn default_parallel(provider: &Provider) -> u32 {
    match provider {
        Provider::Anthropic { .. } => 1,
        Provider::OpenAiCompatible { .. } => 4,
    }
}

fn default_patch_weeks() -> u32 {
    52
}

fn default_ai_instructions() -> String {
    crate::merge::ai::DEFAULT_INSTRUCTIONS.to_owned()
}

fn default_provider() -> Provider {
    Provider::claude("")
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: default_provider(),
            ignored: Default::default(),
            ignored_prints: Default::default(),
            ignore_rules: String::new(),
            parallel_merges: None,
            show_dependency_conflicts: false,
            game: Default::default(),
            updates: Default::default(),
            sort_categories: Default::default(),
            placed_below: Default::default(),
            aliases: Default::default(),
            notes: Default::default(),
            disabled_order: Default::default(),
            key_in_keyring: false,
            new_steam_key: None,
            steam_key: String::new(),
            ignored_requirements: Default::default(),
            dismissed_patches: Default::default(),
            patch_weeks: default_patch_weeks(),
            last_game_version: None,
            merge_tool: String::new(),
            ai_instructions: default_ai_instructions(),
            hide_category_headers: false,
            fine_for_game: Default::default(),
        }
    }
}

impl Settings {
    /// Whether the user marked `mod_id` as fine for the current game's
    /// major.minor version.
    pub fn is_fine_for(&self, mod_id: &str, game_version: &str) -> bool {
        let target = crate::mods::game_update::major_minor(game_version);
        !target.is_empty() && self.fine_for_game.get(mod_id).is_some_and(|v| *v == target)
    }

    /// Marks or unmarks `mod_id` as fine for `game_version`'s major.minor.
    pub fn set_fine_for(&mut self, mod_id: &str, game_version: &str, fine: bool) {
        let target = crate::mods::game_update::major_minor(game_version);
        if fine && !target.is_empty() {
            self.fine_for_game.insert(mod_id.to_owned(), target.to_owned());
        } else {
            self.fine_for_game.remove(mod_id);
        }
    }
}

/// The order of the Disabled list, where order doesn't affect the game.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisabledOrder {
    #[default]
    Name,
    RecentlyUpdated,
}

pub fn path() -> PathBuf {
    crate::platform::config_dir().join("settings.json")
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|src| serde_json::from_str(&src).ok())
            .unwrap_or_default()
    }

    /// Like [`Settings::load`], but keeps a file that can't be read instead
    /// of letting the next save replace it with defaults. Returns the
    /// problem to show the user, if any.
    pub fn load_checked(path: &Path) -> (Self, Option<String>) {
        let src = match std::fs::read_to_string(path) {
            Ok(src) => src,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => return (Self::default(), Some(keep_unreadable(path, &e.to_string()))),
        };
        match serde_json::from_str(&src) {
            Ok(settings) => (settings, None),
            Err(e) => (Self::default(), Some(keep_unreadable(path, &e.to_string()))),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("json.tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut on_disk = self.clone();
        if self.key_in_keyring {
            *api_key_mut(&mut on_disk.provider) = String::new();
        }
        let mut file = options.open(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(&on_disk).map_err(io::Error::other)?)?;
        file.sync_all()?;
        crate::platform::rename(&tmp, path)
    }

    /// Brings in the keyring: a key still in the file (from before the
    /// keyring was used, or saved while there was none) moves there, and an
    /// empty one is filled in from it. Blocks; call off the main thread.
    ///
    /// Nothing is saved here: the caller applies the result to the live
    /// settings and saves from the main thread, so a copy loaded before a
    /// keyring prompt can't overwrite newer settings.
    pub fn with_keyring(self) -> Keyring {
        self.with_keyring_using(crate::secrets::get, crate::secrets::set)
    }

    fn with_keyring_using(mut self, get: impl Fn(&str) -> Result<Option<String>, String>, set: impl Fn(&str, &str) -> Result<(), String>) -> Keyring {
        let mut moved = false;
        let mut moved_steam_key = None;
        let kind = crate::secrets::kind(&self.provider);
        let is_openai = matches!(self.provider, Provider::OpenAiCompatible { .. });
        let key = api_key_mut(&mut self.provider);
        *key = key.trim().to_owned();
        if !key.is_empty() {
            if !self.key_in_keyring {
                match set(&kind, key) {
                    Ok(()) => {
                        self.key_in_keyring = true;
                        moved = true;
                    }
                    Err(e) => {
                        crate::diagnostics::log!("secrets", "Could not move {kind} API key to keyring: {e}");
                    }
                }
            }
        } else {
            self.key_in_keyring = false;
            match get(&kind) {
                Ok(Some(found)) if !found.trim().is_empty() => {
                    *key = found.trim().to_owned();
                    self.key_in_keyring = true;
                }
                Ok(Some(_)) | Ok(None) => {
                    if is_openai && kind != "openai-compatible:invalid" {
                        match get(crate::secrets::LEGACY_OPENAI) {
                            Ok(Some(legacy)) => {
                                let legacy = legacy.trim().to_owned();
                                if !legacy.is_empty() {
                                    *key = legacy.clone();
                                    match set(&kind, &legacy) {
                                        Ok(()) => {
                                            let _ = set(crate::secrets::LEGACY_OPENAI, "");
                                            self.key_in_keyring = true;
                                            moved = true;
                                        }
                                        Err(e) => {
                                            crate::diagnostics::log!("secrets", "Could not migrate legacy OpenAI API key to {kind}: {e}");
                                        }
                                    }
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                crate::diagnostics::log!("secrets", "Could not read legacy OpenAI API key from keyring: {e}");
                            }
                        }
                    }
                }
                Err(e) => {
                    crate::diagnostics::log!("secrets", "Could not read {kind} API key from keyring: {e}");
                }
            }
        }
        // A Steam key saved while there was no keyring moves there too.
        if !self.steam_key.is_empty() {
            match set(crate::secrets::STEAM, &self.steam_key) {
                Ok(()) => {
                    moved_steam_key = Some(std::mem::take(&mut self.steam_key));
                    moved = true;
                }
                Err(e) => {
                    crate::diagnostics::log!("secrets", "Could not move Steam API key to keyring: {e}");
                }
            }
        }
        Keyring {
            settings: self,
            moved,
            moved_steam_key,
        }
    }

    /// The provider to use, with an empty Anthropic key filled in from
    /// `ANTHROPIC_API_KEY`. `None` if it isn't usable yet.
    /// How many objects Merge All merges at once.
    pub fn merges_at_once(&self) -> usize {
        self.parallel_merges.unwrap_or_else(|| default_parallel(&self.provider)).clamp(1, MAX_PARALLEL) as usize
    }

    pub fn ready_provider(&self) -> Option<Provider> {
        match &self.provider {
            Provider::Anthropic { api_key, model } if api_key.trim().is_empty() => std::env::var("ANTHROPIC_API_KEY")
                .ok()
                .map(|key| key.trim().to_owned())
                .filter(|key| !key.is_empty())
                .map(|api_key| Provider::Anthropic { api_key, model: model.clone() }),
            Provider::OpenAiCompatible { base_url, model, .. } if model.trim().is_empty() || crate::merge::ai::validate_base_url(base_url).is_err() => None,
            p => {
                let mut p = p.clone();
                *api_key_mut(&mut p) = api_key_mut(&mut p).trim().to_owned();
                Some(p)
            }
        }
    }
}

/// What [`Settings::with_keyring`] did, for the caller to apply and save.
#[derive(Debug, Clone)]
pub struct Keyring {
    pub settings: Settings,
    /// Keys moved from the file into the keyring, so the settings need
    /// saving again without them.
    pub moved: bool,
    /// The Steam key that moved, to clear from the live copy only if it is
    /// still the same.
    pub moved_steam_key: Option<String>,
}

/// Moves an unreadable settings file aside, for the user to inspect, and
/// gives the message to show.
fn keep_unreadable(path: &Path, error: &str) -> String {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let kept = path.with_extension(format!("json.unreadable-{stamp}"));
    match crate::platform::rename(path, &kept) {
        Ok(()) => tf!(
            "Settings could not be read ({error}) and were reset; the old file was kept as {file}",
            error = error,
            file = kept.file_name().unwrap_or_default().to_string_lossy()
        ),
        Err(_) => tf!("Settings could not be read ({error}) and were reset", error = error),
    }
}

pub fn api_key_mut(provider: &mut Provider) -> &mut String {
    match provider {
        Provider::Anthropic { api_key, .. } | Provider::OpenAiCompatible { api_key, .. } => api_key,
    }
}

/// Defaults for a freshly chosen OpenAI-compatible provider.
pub fn openrouter() -> Provider {
    Provider::OpenAiCompatible {
        base_url: OPENROUTER_URL.into(),
        model: String::new(),
        api_key: String::new(),
        api: crate::merge::ai::OpenAiApi::ChatCompletions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_privately_and_loads() {
        let path = std::env::temp_dir().join(format!("drukhal-settings-{}/settings.json", std::process::id()));
        assert_eq!(Settings::load(&path), Settings::default());
        let s = Settings {
            provider: Provider::OpenAiCompatible {
                base_url: "http://localhost:11434/v1".into(),
                model: "qwen".into(),
                api_key: String::new(),
                api: crate::merge::ai::OpenAiApi::ChatCompletions,
            },
            ignored: ["file:x".to_owned()].into(),
            ignored_prints: [(
                "file:x".to_owned(),
                vec![crate::merge::patch::Print {
                    mod_id: "mod/a.mod".into(),
                    name: "Mod A".into(),
                    file: "x".into(),
                    hash: "abcd".into(),
                }],
            )]
            .into(),
            ignore_rules: "gfx/**".into(),
            parallel_merges: Some(3),
            show_dependency_conflicts: true,
            game: GameOptions {
                launch_args: "-debug".into(),
                close_after_launch: true,
                ..Default::default()
            },
            updates: UpdateOptions {
                check_at_startup: true,
                skipped_version: Some("0.2.0".into()),
                prereleases: true,
            },
            sort_categories: [("mod/ugc_1.mod".to_owned(), "ui".to_owned())].into(),
            placed_below: [("mod/ugc_3.mod".to_owned(), "mod/ugc_1.mod".to_owned())].into(),
            aliases: [("mod/ugc_2.mod".to_owned(), "UIOD".to_owned())].into(),
            notes: [("mod/ugc_2.mod".to_owned(), "Keep below Giga".to_owned())].into(),
            disabled_order: DisabledOrder::RecentlyUpdated,
            key_in_keyring: false,
            new_steam_key: None,
            steam_key: String::new(),
            ignored_requirements: Default::default(),
            dismissed_patches: Default::default(),
            patch_weeks: default_patch_weeks(),
            last_game_version: None,
            merge_tool: "meld {left} {right}".into(),
            ai_instructions: "Answer briefly.".into(),
            hide_category_headers: true,
            fine_for_game: [("mod/ugc_4.mod".to_owned(), "4.1".to_owned())].into(),
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        assert!(s.ready_provider().is_some());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(
            Settings {
                provider: openrouter(),
                ..Default::default()
            }
            .ready_provider()
            .is_none(),
            "needs a model"
        );

        // With the key in the keyring, the file leaves it out.
        let mut with_key = Settings {
            provider: Provider::claude("sk-secret"),
            ..Default::default()
        };
        with_key.save(&path).unwrap();
        assert!(
            std::fs::read_to_string(&path).unwrap().contains("sk-secret"),
            "no keyring: kept in the private file"
        );
        with_key.key_in_keyring = true;
        with_key.save(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("sk-secret"));
        assert_eq!(with_key.provider, Provider::claude("sk-secret"), "still in memory");

        // The Steam key is in the file only while no keyring holds it.
        assert!(!std::fs::read_to_string(&path).unwrap().contains("steam_key"));
        let with_steam = Settings {
            steam_key: "STEAMKEY".into(),
            ..Default::default()
        };
        with_steam.save(&path).unwrap();
        assert_eq!(Settings::load(&path).steam_key, "STEAMKEY");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn reads_settings_from_before_game_options() {
        let old = r#"{"provider":{"kind":"anthropic","api_key":"k"},"ignored":[]}"#;
        let s: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(s.game, GameOptions::default());
        assert_eq!(s.updates, UpdateOptions::default());
        assert_eq!(
            s.ai_instructions,
            crate::merge::ai::DEFAULT_INSTRUCTIONS,
            "old settings get the prompt baseline"
        );
    }

    #[test]
    fn keeps_an_unreadable_settings_file() {
        let dir = std::env::temp_dir().join(format!("drukhal-settings-unreadable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        assert_eq!(Settings::load_checked(&path), (Settings::default(), None), "no file: no problem");
        std::fs::write(&path, r#"{"provider":"a newer build's value"#).unwrap();
        let (settings, problem) = Settings::load_checked(&path);
        assert_eq!(settings, Settings::default());
        let problem = problem.expect("the problem is reported");
        assert!(problem.contains("unreadable-"), "{problem}");
        assert!(!path.exists(), "the broken file is moved aside, never overwritten");
        assert!(
            std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("settings.json.unreadable-"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_the_game_language() {
        let dir = std::env::temp_dir().join(format!("dm-game-language-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(game_language(&dir), "english", "no settings.txt");
        std::fs::write(dir.join("settings.txt"), "gui_scale=1.0\nlanguage=\"l_german\"\n").unwrap();
        assert_eq!(game_language(&dir), "german");
        let options = GameOptions {
            scan_languages: Some(vec!["french".into(), "polish".into()]),
            ..Default::default()
        };
        assert_eq!(options.languages(&dir), ["french".to_owned(), "polish".to_owned()].into());
        assert_eq!(GameOptions::default().languages(&dir), ["german".to_owned()].into());
        assert!(
            GameOptions {
                skip_localisation: true,
                ..options
            }
            .languages(&dir)
            .is_empty()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn with_keyring_leaves_key_in_keyring_false_when_missing() {
        let mut s = Settings {
            provider: Provider::OpenAiCompatible {
                base_url: "http://localhost:11434/v1".into(),
                model: "qwen3".into(),
                api_key: String::new(),
                api: crate::merge::ai::OpenAiApi::ChatCompletions,
            },
            key_in_keyring: true,
            ..Default::default()
        };
        s = s.with_keyring_using(|_| Ok(None), |_, _| Ok(())).settings;
        assert!(!s.key_in_keyring);
        assert_eq!(api_key_mut(&mut s.provider), "");
    }

    #[test]
    fn with_keyring_does_not_rewrite_already_loaded_keyring_key() {
        use std::cell::Cell;
        let writes = Cell::new(0usize);
        let s = Settings {
            provider: Provider::claude("already-loaded"),
            key_in_keyring: true,
            ..Default::default()
        };
        let mut res = s.with_keyring_using(
            |_| unreachable!(),
            |_, _| {
                writes.set(writes.get() + 1);
                Ok(())
            },
        );
        assert_eq!(writes.get(), 0);
        assert!(!res.moved);
        assert!(res.settings.key_in_keyring);
        assert_eq!(api_key_mut(&mut res.settings.provider), "already-loaded");
    }

    #[test]
    fn with_keyring_migrates_plaintext_key_and_keeps_it_when_keyring_fails() {
        use std::cell::RefCell;
        let saved = RefCell::new(Vec::<(String, String)>::new());
        let plain = Settings {
            provider: Provider::OpenAiCompatible {
                base_url: "https://api.example.com/v1".into(),
                model: "m".into(),
                api_key: "  sk-plain  ".into(),
                api: crate::merge::ai::OpenAiApi::ChatCompletions,
            },
            key_in_keyring: false,
            ..Default::default()
        };
        let mut ok_res = plain.clone().with_keyring_using(
            |_| Ok(None),
            |kind, val| {
                saved.borrow_mut().push((kind.to_owned(), val.to_owned()));
                Ok(())
            },
        );
        assert!(ok_res.moved);
        assert!(ok_res.settings.key_in_keyring);
        assert_eq!(api_key_mut(&mut ok_res.settings.provider), "sk-plain");
        assert_eq!(
            saved.borrow().as_slice(),
            &[("openai-compatible:https://api.example.com".to_owned(), "sk-plain".to_owned())]
        );

        let mut err_res = plain.with_keyring_using(|_| Ok(None), |_, _| Err("keyring unavailable".into()));
        assert!(!err_res.moved);
        assert!(!err_res.settings.key_in_keyring);
        assert_eq!(api_key_mut(&mut err_res.settings.provider), "sk-plain");
    }

    #[test]
    fn with_keyring_migrates_legacy_openai_key_and_preserves_it_if_write_fails() {
        use std::cell::RefCell;
        let writes = RefCell::new(Vec::<(String, String)>::new());
        let base = Settings {
            provider: Provider::OpenAiCompatible {
                base_url: "https://openrouter.ai/api/v1".into(),
                model: "m".into(),
                api_key: String::new(),
                api: crate::merge::ai::OpenAiApi::ChatCompletions,
            },
            ..Default::default()
        };
        let mut ok = base.clone().with_keyring_using(
            |kind| {
                if kind == crate::secrets::LEGACY_OPENAI {
                    Ok(Some("sk-legacy".into()))
                } else {
                    Ok(None)
                }
            },
            |kind, val| {
                writes.borrow_mut().push((kind.to_owned(), val.to_owned()));
                Ok(())
            },
        );
        assert!(ok.moved);
        assert!(ok.settings.key_in_keyring);
        assert_eq!(api_key_mut(&mut ok.settings.provider), "sk-legacy");
        assert_eq!(
            writes.borrow().as_slice(),
            &[
                ("openai-compatible:https://openrouter.ai".to_owned(), "sk-legacy".to_owned()),
                (crate::secrets::LEGACY_OPENAI.to_owned(), String::new()),
            ]
        );

        let deleted_legacy = RefCell::new(false);
        let mut fail = base.with_keyring_using(
            |kind| {
                if kind == crate::secrets::LEGACY_OPENAI {
                    Ok(Some("sk-legacy".into()))
                } else {
                    Ok(None)
                }
            },
            |kind, _| {
                if kind == crate::secrets::LEGACY_OPENAI {
                    *deleted_legacy.borrow_mut() = true;
                    return Ok(());
                }
                Err("portal refused write".into())
            },
        );
        assert!(!fail.moved);
        assert!(!fail.settings.key_in_keyring);
        assert_eq!(api_key_mut(&mut fail.settings.provider), "sk-legacy");
        assert!(!*deleted_legacy.borrow(), "must not clear legacy entry if migration write failed");
    }

    #[test]
    fn fine_for_game_tracks_major_minor_and_expires_on_game_update() {
        let mut settings = Settings::default();
        assert!(!settings.is_fine_for("mod/old.mod", "v4.1.2"));

        settings.set_fine_for("mod/old.mod", "v4.1.2", true);
        assert!(settings.is_fine_for("mod/old.mod", "v4.1.2"));
        assert!(settings.is_fine_for("mod/old.mod", "v4.1.9"));
        assert!(!settings.is_fine_for("mod/old.mod", "v4.2.0"));

        settings.set_fine_for("mod/old.mod", "v4.1.2", false);
        assert!(!settings.is_fine_for("mod/old.mod", "v4.1.2"));
    }
}
