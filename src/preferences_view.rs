//! Preferences: the game and where it lives, the AI that merges, how the
//! load order is shown, backups, Steam, the desktop colours and updates.
//! Everything this sheet changes comes from `drukhal-core`'s settings.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use drukhal_core::diagnostics;
use drukhal_core::merge::ai::{self, Provider};
use drukhal_core::merge::{collection, conflicts, external};
use drukhal_core::settings::{self, DisabledOrder, GameOptions, Settings, UpdateOptions};
use drukhal_core::update::{self, Release};
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, text_editor, text_input};
use iced::{Background, Color, Element, Fill, Shadow, Task, Vector};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, RADIUS_LG, RADIUS_MD, c, editor_field, ghost, icon, icons, input_field, pill, segment_track, surface};

const WEBSITE: &str = "https://github.com/Dukko/DrukhalManager";
const ISSUES: &str = "https://github.com/Dukko/DrukhalManager/issues";

/// One line of the keyboard reference: what to press, and what it does.
pub struct Shortcut {
    pub keys: &'static str,
    pub label: fn() -> String,
}

const fn shortcut(keys: &'static str, label: fn() -> String) -> Shortcut {
    Shortcut { keys, label }
}

pub const GENERAL_SHORTCUTS: &[Shortcut] = &[
    shortcut("Ctrl+K", || t!("Command Palette")),
    shortcut("Ctrl+,", || t!("Preferences")),
    shortcut("Ctrl+F", || t!("Focus Search")),
    shortcut("Ctrl+J", || t!("Toggle Bottom Drawer")),
    shortcut("Ctrl+1", || t!("Load Order")),
    shortcut("Ctrl+2", || t!("Conflicts")),
    shortcut("Ctrl+3", || t!("Health")),
    shortcut("Ctrl+4", || t!("Game Encyclopedia")),
    shortcut("Esc", || t!("Close or Go Back")),
];

pub const LOAD_ORDER_SHORTCUTS: &[Shortcut] = &[
    shortcut("Ctrl+S", || t!("Save Load Order")),
    shortcut("Ctrl+Z", || t!("Undo")),
    shortcut("Ctrl+Shift+Z", || t!("Redo")),
    shortcut("Ctrl+Up / Down", || t!("Select Previous / Next Mod")),
    shortcut("Ctrl+Space", || t!("Toggle Selected Mod")),
    shortcut("Alt+Up / Down", || t!("Move Selected Mod")),
    shortcut("F5", || t!("Reload Mods")),
    shortcut("Ctrl+Enter", || t!("Launch the Game")),
];

/// The conflict page's keys, as `conflicts_view::chord` handles them.
pub const CONFLICT_SHORTCUTS: &[Shortcut] = &[
    shortcut("Ctrl+B", || t!("Toggle Queue Panel")),
    shortcut("Alt+Page Down", || t!("Next Conflict")),
    shortcut("Alt+Page Up", || t!("Previous Conflict")),
    shortcut("Alt+Left", || t!("Use the Left Version")),
    shortcut("Alt+Right", || t!("Use the Right Version")),
    shortcut("Alt+Down", || t!("Next Difference")),
    shortcut("Alt+Up", || t!("Previous Difference")),
    shortcut("Alt+T", || t!("Take Change")),
    shortcut("Alt+M", || t!("Merge with AI")),
    shortcut("Alt+E", || t!("Open in Merge Tool…")),
    shortcut("Alt+Z", || t!("Undo Last Step")),
    shortcut("Alt+S", || t!("Save to Patch")),
    shortcut("Alt+I", || t!("Ignore the Conflict, or Stop Ignoring It")),
    shortcut("Alt+C", || t!("Copy This Over")),
    shortcut("Alt+]", || t!("Next Block")),
    shortcut("Alt+[", || t!("Previous Block")),
    shortcut("Alt+A", || t!("Apply Above")),
    shortcut("Alt+B", || t!("Apply Below")),
    shortcut("Alt+R", || t!("Replace With It")),
    shortcut("Ctrl+Z", || t!("Undo")),
    shortcut("Ctrl+Y", || t!("Use the AI Merge Anyway")),
    shortcut("Ctrl+S", || t!("Save to Patch")),
    shortcut("Ctrl+R", || t!("Scan for Conflicts")),
    shortcut("Ctrl+L", || t!("Look Up Objects")),
    shortcut("Ctrl+Shift+F", || t!("Clean Up the Code")),
];

/// The facts a bug report starts with: versions, the system, and the state
/// of the library. No keys, prompts or file contents.
fn diagnostic_facts(library: &Library) -> Vec<(&'static str, String)> {
    let env = |name: &str| std::env::var(name).unwrap_or_else(|_| "unknown".to_owned());
    vec![
        (
            "DrukhalManager",
            format!("{} ({})", update::CURRENT, drukhal_core::platform::install_kind().name()),
        ),
        (
            "Stellaris",
            library.game.as_ref().and_then(|g| g.version.clone()).unwrap_or_else(|| "not found".to_owned()),
        ),
        ("System", diagnostics::distro()),
        ("Desktop", format!("{} ({})", env("XDG_CURRENT_DESKTOP"), env("XDG_SESSION_TYPE"))),
        ("UI", "iced".to_owned()),
        (
            "Mods",
            format!("{} installed, {} enabled", library.state.mods.len(), library.state.enabled.len()),
        ),
        ("Collection", library.collections.active.clone()),
    ]
}

/// The same report About copies, for the saved settings, so it can be
/// copied from the command palette without opening Preferences.
pub fn diagnostics_report(library: &Library) -> String {
    let (provider, api, model) = match &library.settings.provider {
        Provider::Anthropic { model, .. } => (Kind::Claude, ai::OpenAiApi::ChatCompletions, model),
        Provider::OpenAiCompatible { model, api, .. } => (kind_of(&library.settings.provider), *api, model),
    };
    report(diagnostic_facts(library), provider, api, model)
}

/// The report with the AI provider line, shared by the palette and About so
/// they can't differ.
fn report(mut facts: Vec<(&'static str, String)>, kind: Kind, api: ai::OpenAiApi, model: &str) -> String {
    facts.insert(5, ("AI provider", provider_summary(kind, api, model.trim())));
    diagnostics::report(&facts, 200)
}

/// "Version 3.1.0 (Flatpak)": the version and how this copy was installed.
pub fn version_line() -> String {
    use drukhal_core::platform::InstallKind;
    let kind = match drukhal_core::platform::install_kind() {
        InstallKind::Flatpak => t!("Flatpak"),
        InstallKind::WindowsInstaller => t!("Windows installer"),
        InstallKind::WindowsPortable => t!("Windows, portable"),
        InstallKind::LinuxPackage { package: Some(package) } => tf!("Linux package {package}", package = package),
        InstallKind::LinuxPackage { package: None } => t!("Linux package"),
        InstallKind::Other => t!("Built from source"),
    };
    tf!("Version {version} ({kind})", version = update::CURRENT, kind = kind)
}

fn kind_of(provider: &Provider) -> Kind {
    match provider {
        Provider::Anthropic { .. } => Kind::Claude,
        Provider::OpenAiCompatible {
            base_url,
            api: ai::OpenAiApi::ChatCompletions,
            ..
        } if drukhal_core::merge::ai::is_openrouter(base_url) => Kind::OpenRouter,
        Provider::OpenAiCompatible { .. } => Kind::Other,
    }
}

fn provider_summary(kind: Kind, api: ai::OpenAiApi, model: &str) -> String {
    match kind {
        Kind::Claude => format!("Claude, {model}"),
        Kind::Other if api == ai::OpenAiApi::Responses => format!("OpenAI Responses, {model}"),
        Kind::OpenRouter | Kind::Other => format!("OpenAI-compatible, {model}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Game,
    Mods,
    Merging,
    Ai,
    Steam,
    Appearance,
    Backups,
    Updates,
    Shortcuts,
    About,
}

impl Tab {
    const ALL: [Tab; 10] = [
        Tab::Game,
        Tab::Mods,
        Tab::Merging,
        Tab::Ai,
        Tab::Steam,
        Tab::Appearance,
        Tab::Backups,
        Tab::Updates,
        Tab::Shortcuts,
        Tab::About,
    ];

    fn label(self) -> String {
        match self {
            Tab::Game => t!("The game"),
            Tab::Mods => t!("Mod list"),
            Tab::Merging => t!("Merging"),
            Tab::Ai => t!("AI merging"),
            Tab::Steam => t!("Steam"),
            Tab::Appearance => t!("Appearance"),
            Tab::Backups => t!("Backups"),
            Tab::Updates => t!("Updates"),
            Tab::Shortcuts => t!("Keyboard Shortcuts"),
            Tab::About => t!("About"),
        }
    }

    fn icon(self) -> &'static [u8] {
        match self {
            Tab::Game => icons::GAMES,
            Tab::Mods => icons::LIST,
            Tab::Merging => icons::PATCH,
            Tab::Ai => icons::AI,
            Tab::Steam => icons::LINK,
            Tab::Appearance => icons::SWAP,
            Tab::Backups => icons::FOLDER,
            Tab::Updates => icons::REFRESH,
            Tab::Shortcuts => icons::LIST,
            Tab::About => icons::LINK,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Claude,
    OpenRouter,
    /// Any OpenAI-compatible server, local ones included.
    Other,
}

fn api_key(provider: &Provider) -> &str {
    match provider {
        Provider::Anthropic { api_key, .. } | Provider::OpenAiCompatible { api_key, .. } => api_key,
    }
}

/// The settings being edited, as text until saved.
pub struct Draft {
    tab: Tab,
    kind: Kind,
    api_key: String,
    key_touched: bool,
    initial_secret_kind: String,
    initial_key_in_keyring: bool,
    initial_has_file_key: bool,
    probed_keyring: Option<(String, bool)>,
    model: String,
    base_url: String,
    openai_api: ai::OpenAiApi,
    data_dir: String,
    executable: String,
    extra_mod_dir: String,
    launch_args: String,
    merged_name: String,
    refresh_descriptors: bool,
    close_after_launch: bool,
    merge_to_extra: bool,
    game_language: String,
    scan_languages: BTreeSet<String>,
    skip_localisation: bool,
    parallel: u32,
    instructions: text_editor::Content,
    merge_tool: String,
    steam_key: String,
    steam_saved: bool,
    /// Whether the user typed into the Steam key field, so a keyring read
    /// that finishes later doesn't replace what they typed.
    steam_touched: bool,
    disabled_order: DisabledOrder,
    hide_category_headers: bool,
    patch_weeks: String,
    show_dependency_conflicts: bool,
    check_at_startup: bool,
    prereleases: bool,
    skipped_version: Option<String>,
    backup_dir: PathBuf,
    /// The facts for the bug-report text that don't change while the sheet
    /// is open; the AI provider is added when copying.
    facts: Vec<(&'static str, String)>,
    checking: bool,
    checked: Option<Result<Release, String>>,
    /// What the last action that couldn't fit a field had to say.
    notice: Option<(String, bool)>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Tab(Tab),
    Kind(Kind),
    ApiKey(String),
    AiKeyProbed(String, bool),
    Model(String),
    BaseUrl(String),
    OpenAiApi(ai::OpenAiApi),
    DataDir(String),
    Executable(String),
    ExtraModDir(String),
    LaunchArgs(String),
    MergedName(String),
    RefreshDescriptors(bool),
    CloseAfterLaunch(bool),
    MergeToExtra(bool),
    Language(String, bool),
    SkipLocalisation(bool),
    Parallel(u32),
    Instructions(text_editor::Action),
    ResetInstructions,
    MergeTool(String),
    MergeToolPreset(usize),
    SteamKey(String),
    /// The keyring answered with the key saved for Steam, if any.
    SteamKeyLoaded(Option<String>),
    DisabledOrder(DisabledOrder),
    HideCategoryHeaders(bool),
    ShowDependencyConflicts(bool),
    PatchWeeks(String),
    CheckAtStartup(bool),
    Prereleases(bool),
    IgnoreVersion(String),
    CheckUpdates,
    InstallUpdate,
    Checked(Result<Release, String>),
    ClearAiCache,
    Cleared(String),
    OpenBackups,
    OpenReleases,
    OpenRelease(String),
    OpenSteamKeyPage,
    OpenWebsite,
    OpenIssues,
    CopyDiagnostics,
    OpenLogFolder,
    Save,
    Close,
}

/// What saving did: the settings to use, and whether the game's folders
/// changed, so the mods must be read again.
pub struct Saved {
    pub settings: Settings,
    pub reload: bool,
    pub notice: String,
}

impl Draft {
    pub fn new(library: &Library) -> Self {
        let s = &library.settings;
        let kind = kind_of(&s.provider);
        let (model, base_url, openai_api) = match &s.provider {
            Provider::Anthropic { model, .. } => (model.clone(), String::new(), ai::OpenAiApi::ChatCompletions),
            Provider::OpenAiCompatible { base_url, model, api, .. } => (model.clone(), base_url.clone(), *api),
        };
        let initial_secret_kind = drukhal_core::secrets::kind(&s.provider);
        let initial_key_in_keyring = s.key_in_keyring;
        let initial_has_file_key = !s.key_in_keyring && !api_key(&s.provider).trim().is_empty();
        let path = |p: &Option<PathBuf>| p.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        let game_language = settings::game_language(&library.user_dir);
        let chosen = {
            let mut o = s.game.clone();
            o.skip_localisation = false;
            o.languages(&library.user_dir)
        };
        Self {
            tab: Tab::Game,
            kind,
            api_key: String::new(),
            key_touched: false,
            initial_secret_kind,
            initial_key_in_keyring,
            initial_has_file_key,
            probed_keyring: None,
            model,
            base_url,
            openai_api,
            data_dir: path(&s.game.data_dir),
            executable: path(&s.game.executable),
            extra_mod_dir: path(&s.game.extra_mod_dir),
            launch_args: s.game.launch_args.clone(),
            merged_name: s.game.merged_name.clone().unwrap_or_else(|| collection::DEFAULT_TEMPLATE.to_owned()),
            refresh_descriptors: s.game.refresh_descriptors,
            close_after_launch: s.game.close_after_launch,
            merge_to_extra: s.game.merge_to_extra,
            game_language,
            scan_languages: chosen,
            skip_localisation: s.game.skip_localisation,
            parallel: s
                .parallel_merges
                .unwrap_or_else(|| settings::default_parallel(&s.provider))
                .clamp(1, settings::MAX_PARALLEL),
            instructions: text_editor::Content::with_text(&s.ai_instructions),
            merge_tool: if s.merge_tool.is_empty() {
                external::detect().unwrap_or_default().to_owned()
            } else {
                s.merge_tool.clone()
            },
            steam_key: s.steam_key.clone(),
            steam_saved: !s.steam_key.is_empty(),
            steam_touched: false,
            disabled_order: s.disabled_order,
            hide_category_headers: s.hide_category_headers,
            patch_weeks: s.patch_weeks.to_string(),
            show_dependency_conflicts: s.show_dependency_conflicts,
            check_at_startup: s.updates.check_at_startup,
            prereleases: s.updates.prereleases,
            skipped_version: s.updates.skipped_version.clone(),
            backup_dir: library.backup_dir.clone(),
            facts: diagnostic_facts(library),
            checking: false,
            checked: None,
            notice: None,
        }
    }

    /// Keeps saved-key status accurate if startup keyring resolution finishes
    /// while Preferences is open.
    pub fn sync_from_keyring(&mut self, settings: &Settings) {
        if drukhal_core::secrets::kind(&settings.provider) == self.initial_secret_kind {
            self.initial_key_in_keyring = settings.key_in_keyring;
            self.initial_has_file_key = !settings.key_in_keyring && !api_key(&settings.provider).trim().is_empty();
        }
    }

    fn candidate_provider(&self) -> Provider {
        match self.kind {
            Kind::Claude => Provider::Anthropic {
                api_key: String::new(),
                model: self.model.trim().to_owned(),
            },
            Kind::OpenRouter => Provider::OpenAiCompatible {
                base_url: self.base_url.trim().to_owned(),
                model: self.model.trim().to_owned(),
                api_key: String::new(),
                api: ai::OpenAiApi::ChatCompletions,
            },
            Kind::Other => Provider::OpenAiCompatible {
                base_url: self.base_url.trim().to_owned(),
                model: self.model.trim().to_owned(),
                api_key: String::new(),
                api: self.openai_api,
            },
        }
    }

    fn current_secret_kind(&self) -> String {
        drukhal_core::secrets::kind(&self.candidate_provider())
    }

    /// Reads the Steam key from the system keyring when the sheet opens, so
    /// a key saved there isn't shown as an empty field. Blocks on a possible
    /// unlock prompt, so it runs off the UI thread; a keyring that isn't
    /// available simply leaves the field as it was.
    pub fn load_steam_key(&self) -> Task<Message> {
        Task::perform(
            async {
                tokio::task::spawn_blocking(|| drukhal_core::secrets::get(drukhal_core::secrets::STEAM))
                    .await
                    .unwrap_or_else(|_| Err(t!("The keyring call failed")))
            },
            |found| Message::SteamKeyLoaded(found.ok().flatten().filter(|key| !key.is_empty())),
        )
    }

    /// Applies a message; `Some` when the sheet should close, with what was
    /// saved (`None` inside for Cancel). The task is for work that takes a
    /// moment, such as asking GitHub for the latest release.
    pub fn checked_release(&self) -> Option<&Release> {
        self.checked.as_ref().and_then(|r| r.as_ref().ok())
    }

    pub fn update(&mut self, current: &Settings, message: Message) -> (Option<Result<Option<Saved>, String>>, Task<Message>) {
        let mut task = Task::none();
        match message {
            Message::Tab(tab) => self.tab = tab,
            Message::Kind(kind) => {
                if kind != self.kind {
                    self.kind = kind;
                    self.openai_api = ai::OpenAiApi::ChatCompletions;
                    if self.key_touched {
                        self.api_key.clear();
                        self.key_touched = false;
                    }
                    match kind {
                        Kind::Claude => self.model = ai::builtin_claude_models().first().map(|m| m.id.clone()).unwrap_or_default(),
                        Kind::OpenRouter => {
                            if let Provider::OpenAiCompatible { base_url, .. } = settings::openrouter() {
                                self.base_url = base_url;
                            }
                            self.model.clear();
                        }
                        Kind::Other => {
                            self.base_url = "http://localhost:11434/v1".to_owned();
                            self.model.clear();
                        }
                    }
                    let secret_kind = self.current_secret_kind();
                    if secret_kind != self.initial_secret_kind {
                        task = probe_ai_key(secret_kind);
                    }
                }
            }
            Message::ApiKey(key) => {
                self.api_key = key;
                self.key_touched = true;
            }
            Message::AiKeyProbed(kind, has) => {
                self.probed_keyring = Some((kind, has));
            }
            Message::Model(model) => self.model = model,
            Message::BaseUrl(url) => {
                let old_kind = self.current_secret_kind();
                self.base_url = url;
                let new_kind = self.current_secret_kind();
                if new_kind != old_kind && new_kind != self.initial_secret_kind {
                    task = probe_ai_key(new_kind);
                }
            }
            Message::OpenAiApi(api) => self.openai_api = api,
            Message::DataDir(dir) => self.data_dir = dir,
            Message::Executable(exe) => self.executable = exe,
            Message::ExtraModDir(dir) => self.extra_mod_dir = dir,
            Message::LaunchArgs(args) => self.launch_args = args,
            Message::MergedName(name) => self.merged_name = name,
            Message::RefreshDescriptors(on) => self.refresh_descriptors = on,
            Message::CloseAfterLaunch(on) => self.close_after_launch = on,
            Message::MergeToExtra(on) => self.merge_to_extra = on,
            Message::Language(id, on) => {
                if on {
                    self.scan_languages.insert(id);
                } else {
                    self.scan_languages.remove(&id);
                }
            }
            Message::SkipLocalisation(on) => self.skip_localisation = on,
            Message::Parallel(n) => self.parallel = n.clamp(1, settings::MAX_PARALLEL),
            Message::Instructions(action) => self.instructions.perform(action),
            Message::ResetInstructions => self.instructions = text_editor::Content::with_text(ai::DEFAULT_INSTRUCTIONS),
            Message::MergeTool(command) => self.merge_tool = command,
            Message::MergeToolPreset(i) => {
                if let Some((_, command)) = external::PRESETS.get(i) {
                    self.merge_tool = (*command).to_owned();
                }
            }
            Message::SteamKey(key) => {
                self.steam_key = key;
                self.steam_saved = true;
                self.steam_touched = true;
            }
            Message::SteamKeyLoaded(key) => {
                if !self.steam_touched
                    && let Some(key) = key
                {
                    self.steam_key = key;
                    self.steam_saved = true;
                }
            }
            Message::DisabledOrder(order) => self.disabled_order = order,
            Message::HideCategoryHeaders(on) => self.hide_category_headers = on,
            Message::ShowDependencyConflicts(on) => self.show_dependency_conflicts = on,
            Message::PatchWeeks(weeks) => self.patch_weeks = weeks,
            Message::CheckAtStartup(on) => self.check_at_startup = on,
            Message::Prereleases(on) => self.prereleases = on,
            Message::IgnoreVersion(version) => {
                self.skipped_version = Some(version);
                self.notice = Some((t!("This version won't be mentioned again"), false));
            }
            Message::CheckUpdates => {
                self.checking = true;
                self.checked = None;
                let prereleases = self.prereleases;
                task = Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || update::latest(prereleases))
                            .await
                            .unwrap_or_else(|_| Err(t!("The check failed")))
                    },
                    Message::Checked,
                );
            }
            Message::InstallUpdate => {}
            Message::Checked(result) => {
                self.checking = false;
                self.checked = Some(result);
            }
            Message::ClearAiCache => {
                task = Task::perform(
                    async {
                        tokio::task::spawn_blocking(|| drukhal_core::merge::ai_cache::clear().map_err(|e| e.to_string()))
                            .await
                            .unwrap_or_else(|_| Err(t!("The cache couldn't be cleared")))
                    },
                    |result| {
                        Message::Cleared(match result {
                            Ok(()) => t!("Cache cleared"),
                            Err(error) => tf!("Could not clear the AI cache: {error}", error = error),
                        })
                    },
                )
            }
            Message::Cleared(notice) => self.notice = Some((notice, false)),
            Message::OpenBackups => self.open(&self.backup_dir.display().to_string()),
            Message::OpenReleases => self.open(update::RELEASES_URL),
            Message::OpenRelease(url) => self.open(&url),
            Message::OpenSteamKeyPage => self.open("https://steamcommunity.com/dev/apikey"),
            Message::OpenWebsite => self.open(WEBSITE),
            Message::OpenIssues => self.open(ISSUES),
            Message::CopyDiagnostics => {
                task = iced::clipboard::write(report(self.facts.clone(), self.kind, self.openai_api, &self.model));
                self.notice = Some((t!("Copied the diagnostics; paste them into your bug report"), false));
            }
            Message::OpenLogFolder => {
                let dir = diagnostics::dir();
                match std::fs::create_dir_all(&dir) {
                    Ok(()) => self.open(&dir.display().to_string()),
                    Err(e) => self.notice = Some((tf!("Could not open the log folder: {error}", error = e), true)),
                }
            }
            Message::Close => return (Some(Ok(None)), task),
            Message::Save => return (Some(self.save(current).map(Some)), task),
        }
        (None, task)
    }

    fn open(&mut self, target: &str) {
        if let Err(error) = drukhal_core::platform::open(target) {
            self.notice = Some((tf!("Could not open {target}: {error}", target = target, error = error), true));
        }
    }

    fn save(&self, current: &Settings) -> Result<Saved, String> {
        self.save_to(current, &settings::path(), drukhal_core::secrets::get, drukhal_core::secrets::set)
    }

    fn save_to(
        &self,
        current: &Settings,
        path: &Path,
        get_secret: impl Fn(&str) -> Result<Option<String>, String>,
        set_secret: impl Fn(&str, &str) -> Result<(), String>,
    ) -> Result<Saved, String> {
        let mut s = current.clone();
        let trimmed_base_url = self.base_url.trim().to_owned();
        if matches!(self.kind, Kind::OpenRouter | Kind::Other) && !trimmed_base_url.is_empty() {
            drukhal_core::merge::ai::validate_base_url(&trimmed_base_url)?;
        }
        s.provider = self.candidate_provider();
        let new_kind = drukhal_core::secrets::kind(&s.provider);
        let origin_changed = new_kind != drukhal_core::secrets::kind(&current.provider);
        let typed_key = self.api_key.trim().to_owned();
        let current_key = api_key(&current.provider).trim().to_owned();
        let mut notice = t!("Settings saved");
        if !typed_key.is_empty() {
            // The keyring keeps the key; without one, the settings file does.
            match set_secret(&new_kind, &typed_key) {
                Ok(()) => {
                    *settings::api_key_mut(&mut s.provider) = typed_key;
                    s.key_in_keyring = true;
                }
                Err(e) => {
                    *settings::api_key_mut(&mut s.provider) = typed_key;
                    s.key_in_keyring = false;
                    notice = tf!(
                        "Settings saved. The keyring couldn't be reached ({error}), so the key is in the settings file, readable only by you.",
                        error = e
                    );
                }
            }
        } else if !origin_changed {
            if current.key_in_keyring {
                s.key_in_keyring = true;
                if !current_key.is_empty() {
                    *settings::api_key_mut(&mut s.provider) = current_key;
                }
            } else if !current_key.is_empty() {
                *settings::api_key_mut(&mut s.provider) = current_key;
                s.key_in_keyring = false;
            } else {
                s.key_in_keyring = false;
            }
        } else {
            s.key_in_keyring = false;
            if new_kind != "openai-compatible:invalid"
                && let Ok(Some(found)) = get_secret(&new_kind)
            {
                let found = found.trim().to_owned();
                if !found.is_empty() {
                    *settings::api_key_mut(&mut s.provider) = found;
                    s.key_in_keyring = true;
                }
            }
        }
        // The Steam key is changed only when something was typed.
        let steam = self.steam_key.trim().to_owned();
        if !steam.is_empty() && steam != current.steam_key {
            match set_secret(drukhal_core::secrets::STEAM, &steam) {
                Ok(()) => s.steam_key.clear(),
                Err(e) => {
                    s.steam_key = steam;
                    notice = tf!(
                        "Settings saved. The keyring couldn't be reached ({error}), so the Steam key is in the settings file, readable only by you.",
                        error = e
                    );
                }
            }
        }
        s.parallel_merges = Some(self.parallel).filter(|&n| n != settings::default_parallel(&s.provider));
        s.ai_instructions = self.instructions.text().trim().to_owned();
        s.merge_tool = self.merge_tool.trim().to_owned();
        s.disabled_order = self.disabled_order;
        s.hide_category_headers = self.hide_category_headers;
        s.show_dependency_conflicts = self.show_dependency_conflicts;
        s.patch_weeks = self.patch_weeks.trim().parse().unwrap_or(current.patch_weeks).clamp(1, 520);
        s.updates = UpdateOptions {
            check_at_startup: self.check_at_startup,
            skipped_version: self.skipped_version.clone(),
            prereleases: self.prereleases,
        };
        let path_opt = |t: &str| (!t.trim().is_empty()).then(|| PathBuf::from(t.trim()));
        let merged = self.merged_name.trim();
        s.game = GameOptions {
            executable: path_opt(&self.executable),
            data_dir: path_opt(&self.data_dir),
            launch_args: self.launch_args.trim().to_owned(),
            refresh_descriptors: self.refresh_descriptors,
            close_after_launch: self.close_after_launch,
            scan_languages: {
                let picked: Vec<String> = self.scan_languages.iter().cloned().collect();
                // Just the game's language keeps following the game.
                (picked != [self.game_language.clone()]).then_some(picked)
            },
            skip_localisation: self.skip_localisation,
            merged_name: (collection::is_template(merged) && merged != collection::DEFAULT_TEMPLATE).then(|| merged.to_owned()),
            merge_to_zip: current.game.merge_to_zip,
            extra_mod_dir: path_opt(&self.extra_mod_dir),
            merge_to_extra: self.merge_to_extra,
        };
        s.save(path).map_err(|e| tf!("Could not save settings: {error}", error = e))?;
        let reload =
            s.game.data_dir != current.game.data_dir || s.game.executable != current.game.executable || s.game.extra_mod_dir != current.game.extra_mod_dir;
        Ok(Saved { settings: s, reload, notice })
    }

    pub fn view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let content: Element<'a, Message> = match self.tab {
            Tab::Game => self.game_page(p),
            Tab::Mods => self.mods_page(p),
            Tab::Merging => self.merging_page(p),
            Tab::Ai => self.ai_page(p),
            Tab::Steam => self.steam_page(p),
            Tab::Appearance => appearance_page(p),
            Tab::Backups => self.backups_page(p),
            Tab::Updates => self.updates_page(p),
            Tab::Shortcuts => shortcuts_page(p),
            Tab::About => self.about_page(p),
        };
        let rail = column(Tab::ALL.into_iter().map(|tab| {
            let on = tab == self.tab;
            let fg = if on { p.on_window } else { p.muted };
            button(
                row![icon(tab.icon(), 18, fg), text(tab.label()).size(13).color(c(fg))]
                    .spacing(10)
                    .align_y(iced::Center),
            )
            .width(Fill)
            .padding([9, 12])
            .on_press(Message::Tab(tab))
            .style(move |_, s| if on { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
            .into()
        }))
        .spacing(3)
        .width(190);
        let notice: Element<'a, Message> = match &self.notice {
            Some((message, error)) => text(message.as_str()).size(12).color(c(if *error { p.error } else { p.success })).into(),
            None => space().height(0).into(),
        };
        let card = container(
            column![
                text(t!("Preferences")).size(22),
                notice,
                row![rail, container(scrollable(content).height(Fill)).width(Fill)].spacing(14).height(Fill),
                row![
                    space().width(Fill),
                    button(text(t!("Cancel")).size(14))
                        .padding([10, 18])
                        .on_press(Message::Close)
                        .style(move |_, s| ghost(p.on_window, s)),
                    button(text(t!("Save")).size(14).color(c(p.on_accent)))
                        .padding([10, 18])
                        .on_press(Message::Save)
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8),
            ]
            .spacing(12),
        )
        .padding(22)
        .width(880)
        .max_height(760)
        .style(move |_| container::Style {
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                offset: Vector::new(0.0, 12.0),
                blur_radius: 40.0,
            },
            ..surface(p.container_high, p.on_window, RADIUS_LG)
        });
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
            ..Default::default()
        }))
        .on_press(Message::Close);
        stack![scrim, container(opaque(card)).center(Fill)].into()
    }

    fn group<'a>(&'a self, p: &'a Palette, title: String, rows: Vec<Element<'a, Message>>) -> Element<'a, Message> {
        container(column(std::iter::once(text(title).size(15).color(c(p.accent)).into()).chain(rows)).spacing(8))
            .padding([14, 18])
            .width(Fill)
            .style(move |_| crate::style::panel(p))
            .into()
    }

    fn label<'a>(&'a self, p: &'a Palette, hint: String) -> Element<'a, Message> {
        text(hint).size(12).color(c(p.muted)).into()
    }

    fn input<'a>(&'a self, p: &'a Palette, placeholder: String, value: &'a str, on: fn(String) -> Message) -> Element<'a, Message> {
        text_input(&placeholder, value)
            .on_input(on)
            .padding([8, 12])
            .width(Fill)
            .style(move |_, s| input_field(p, s))
            .into()
    }

    fn toggle<'a>(&'a self, _p: &'a Palette, label: String, on: bool, on_toggle: fn(bool) -> Message) -> Element<'a, Message> {
        row![text(label).size(13).width(Fill), iced::widget::toggler(on).on_toggle(on_toggle).size(18)]
            .spacing(12)
            .align_y(iced::Center)
            .into()
    }

    fn game_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let folders = self.group(
            p,
            t!("Where the game is"),
            vec![
                self.label(p, t!("Game executable (empty: found in the Steam libraries)")),
                self.input(p, t!("Path to stellaris"), &self.executable, Message::Executable),
                self.label(p, t!("Game data folder (empty: found on its own)")),
                self.input(p, "~/.local/share/Paradox Interactive/Stellaris".to_owned(), &self.data_dir, Message::DataDir),
                self.label(p, t!("Another folder to load mods from")),
                self.input(p, t!("None"), &self.extra_mod_dir, Message::ExtraModDir),
                self.toggle(p, t!("Write merged mods into that folder"), self.merge_to_extra, Message::MergeToExtra),
            ],
        );
        let launching = self.group(
            p,
            t!("Launching"),
            vec![
                self.label(p, t!("Game launch options")),
                self.input(p, "-debug".to_owned(), &self.launch_args, Message::LaunchArgs),
                self.label(p, tf!("Steam syntax works too, for example {example}", example = "prime-run %command% -debug")),
                self.toggle(
                    p,
                    t!("Refresh descriptors before playing"),
                    self.refresh_descriptors,
                    Message::RefreshDescriptors,
                ),
                self.toggle(p, t!("Close after launching the game"), self.close_after_launch, Message::CloseAfterLaunch),
            ],
        );
        let note = if drukhal_core::platform::is_flatpak() {
            t!("In the Flatpak, Steam starts the game, so set launch options in Steam: right-click Stellaris, choose Properties, then Launch Options.")
        } else {
            String::new()
        };
        let mut page = column![folders, launching].spacing(12);
        if !note.is_empty() {
            page = page.push(text(note).size(12).color(c(p.warning)));
        }
        page.into()
    }

    fn mods_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let segment = |label: String, order: DisabledOrder| {
            let on = self.disabled_order == order;
            button(text(label).size(13))
                .padding([8, 14])
                .on_press(Message::DisabledOrder(order))
                .style(move |_, s| crate::style::segment(p, on, false, s))
        };
        let list = self.group(
            p,
            t!("The load order"),
            vec![
                self.toggle(p, t!("Hide category headers"), self.hide_category_headers, Message::HideCategoryHeaders),
                self.toggle(
                    p,
                    t!("Show conflicts between a mod and the mods it depends on"),
                    self.show_dependency_conflicts,
                    Message::ShowDependencyConflicts,
                ),
                self.label(p, t!("Smart Sort sections and where you placed mods are set in Sort Load Order.")),
            ],
        );
        let disabled = self.group(
            p,
            t!("The disabled list"),
            vec![
                self.label(p, t!("How the mods you turned off are ordered")),
                container(
                    row![
                        segment(t!("By name"), DisabledOrder::Name),
                        segment(t!("Recently updated"), DisabledOrder::RecentlyUpdated)
                    ]
                    .spacing(4),
                )
                .padding(4)
                .style(move |_| segment_track(p))
                .into(),
            ],
        );
        let patches = self.group(
            p,
            t!("Suggested patches"),
            vec![
                self.label(p, t!("Suggested patches not updated in this many weeks are hidden")),
                self.input(p, "52".to_owned(), &self.patch_weeks, Message::PatchWeeks),
            ],
        );
        column![list, disabled, patches].spacing(12).into()
    }

    fn merging_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let mut languages = column![].spacing(4);
        for &(id, name) in conflicts::LANGUAGES {
            let on = self.scan_languages.contains(id);
            let subtitle = if self.game_language == id {
                tf!("{name} · the game's language", name = name)
            } else {
                name.to_owned()
            };
            languages = languages.push(
                row![
                    text(subtitle).size(13).width(Fill),
                    iced::widget::toggler(on).on_toggle(move |on| Message::Language(id.to_owned(), on)).size(18),
                ]
                .spacing(12)
                .align_y(iced::Center),
            );
        }
        let scan = self.group(
            p,
            t!("Conflict scan"),
            vec![
                self.label(
                    p,
                    t!("Localisation in languages you don't play in adds conflicts you don't need to solve. Changes apply on the next scan."),
                ),
                self.toggle(p, t!("Read localisation at all"), !self.skip_localisation, |on| Message::SkipLocalisation(!on)),
                languages.into(),
            ],
        );
        let name_ok = collection::is_template(self.merged_name.trim());
        let merged = self.group(
            p,
            t!("Merge into one mod"),
            vec![
                self.label(p, t!("Merged mod name; {Name} stands for the collection's name")),
                self.input(p, collection::DEFAULT_TEMPLATE.to_owned(), &self.merged_name, Message::MergedName),
                if name_ok {
                    space().height(0).into()
                } else {
                    text(t!("Needs {Name}, or every collection's merge gets the same name"))
                        .size(12)
                        .color(c(p.error))
                        .into()
                },
            ],
        );
        let mut presets = row![].spacing(6);
        for (i, (name, _)) in external::PRESETS.iter().enumerate() {
            presets = presets.push(
                button(text(*name).size(12))
                    .padding([6, 10])
                    .on_press(Message::MergeToolPreset(i))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
            );
        }
        let tool = self.group(
            p,
            t!("External merge tool"),
            vec![
                self.label(p, t!("Merge Tool…, on the Conflicts page and when merging a file, opens two versions in this program, and uses what you save. {left}, {right}, {base} and {output} stand for the files.")),
                text_input("meld {left} {right}", &self.merge_tool).on_input(Message::MergeTool).padding([8, 12]).width(Fill).font(MONO).style(move |_, s| input_field(p, s)).into(),
                presets.into(),
            ],
        );
        column![scan, merged, tool].spacing(12).into()
    }

    fn ai_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let segment = |label: String, kind: Kind| {
            let on = self.kind == kind;
            button(text(label).size(13))
                .padding([8, 14])
                .on_press(Message::Kind(kind))
                .style(move |_, s| crate::style::segment(p, on, false, s))
        };
        let cur = self.current_secret_kind();
        let in_keyring = (cur == self.initial_secret_kind && self.initial_key_in_keyring)
            || (cur != self.initial_secret_kind && self.probed_keyring.as_ref().is_some_and(|(k, has)| *k == cur && *has));
        let in_file = cur == self.initial_secret_kind && self.initial_has_file_key;
        let key_hint = if in_keyring && self.api_key.is_empty() {
            t!("A key is saved in the keyring; type a new one to replace it")
        } else if in_file && self.api_key.is_empty() {
            t!("A key is saved in the settings file; type a new one to replace it")
        } else {
            t!("API key")
        };
        let mut fields = vec![
            container(
                row![
                    segment(t!("Claude"), Kind::Claude),
                    segment(t!("OpenRouter"), Kind::OpenRouter),
                    segment(t!("Other"), Kind::Other)
                ]
                .spacing(4),
            )
            .padding(4)
            .style(move |_| segment_track(p))
            .into(),
            self.label(p, t!("API key")),
            text_input(&key_hint, &self.api_key)
                .on_input(Message::ApiKey)
                .secure(true)
                .padding([8, 12])
                .width(Fill)
                .style(move |_, s| input_field(p, s))
                .into(),
        ];
        match self.kind {
            Kind::Claude => {
                fields.push(self.label(p, t!("Model")));
                let models = row(ai::builtin_claude_models().into_iter().map(|m| {
                    let on = m.id == self.model;
                    button(text(m.name).size(12))
                        .padding([7, 12])
                        .on_press(Message::Model(m.id))
                        .style(move |_, s| crate::style::segment(p, on, false, s))
                        .into()
                }))
                .spacing(4)
                .wrap();
                fields.push(container(models).padding(4).style(move |_| surface(p.container_low, p.on_window, 22.0)).into());
                fields.push(self.label(p, t!("Leave the key empty to use the ANTHROPIC_API_KEY environment variable.")));
            }
            Kind::OpenRouter => {
                fields.push(self.label(p, t!("Model, as OpenRouter names it")));
                fields.push(self.input(p, "anthropic/claude-sonnet-5.5".to_owned(), &self.model, Message::Model));
            }
            Kind::Other => {
                let api_segment = |label: String, api: ai::OpenAiApi| {
                    let on = self.openai_api == api;
                    button(text(label).size(13))
                        .padding([8, 14])
                        .on_press(Message::OpenAiApi(api))
                        .style(move |_, s| crate::style::segment(p, on, false, s))
                };
                fields.push(self.label(p, t!("API")));
                fields.push(
                    container(
                        row![
                            api_segment(t!("Chat Completions"), ai::OpenAiApi::ChatCompletions),
                            api_segment(t!("Responses"), ai::OpenAiApi::Responses),
                        ]
                        .spacing(4),
                    )
                    .padding(4)
                    .style(move |_| segment_track(p))
                    .into(),
                );
                let (server_label, server_hint, model_hint) = match self.openai_api {
                    ai::OpenAiApi::ChatCompletions => (t!("Server, the part before /chat/completions"), "http://localhost:11434/v1", "qwen3"),
                    ai::OpenAiApi::Responses => (t!("Server, the part before /responses"), "https://api.openai.com/v1", "gpt-5"),
                };
                fields.push(self.label(p, server_label));
                fields.push(self.input(p, server_hint.to_owned(), &self.base_url, Message::BaseUrl));
                fields.push(self.label(p, t!("Model")));
                fields.push(self.input(p, model_hint.to_owned(), &self.model, Message::Model));
                fields.push(self.label(p, t!("OpenRouter, or a local server such as Ollama (http://localhost:11434/v1) or LM Studio (http://localhost:1234/v1). Use a model that's good at code; small local models often produce broken merges.")));
            }
        }
        let choice = self.group(p, t!("AI merging"), fields);
        let parallel = self.group(
            p,
            t!("Merge All"),
            vec![
                self.label(
                    p,
                    tf!("Merges at once: {count} (1 to {max})", count = self.parallel, max = settings::MAX_PARALLEL),
                ),
                row![
                    iced::widget::slider(1..=settings::MAX_PARALLEL, self.parallel, Message::Parallel)
                        .width(Fill)
                        .step(1_u32),
                    text(self.parallel.to_string()).font(MONO).size(13).color(c(p.muted)).width(24),
                ]
                .spacing(10)
                .align_y(iced::Center)
                .into(),
                self.label(
                    p,
                    t!("How many objects Merge All sends to the provider at the same time. Lower it if the provider rate-limits you."),
                ),
            ],
        );
        let instructions = self.group(
            p,
            t!("Model instructions"),
            vec![
                self.label(
                    p,
                    t!("Sent with every AI request. The default asks the model to work from the text it was given and keep its reasoning short."),
                ),
                text_editor(&self.instructions)
                    .on_action(Message::Instructions)
                    .padding(10)
                    .height(150)
                    .style(move |_, s| editor_field(p, s))
                    .into(),
                row![
                    button(text(t!("Reset to default")).size(12))
                        .padding([6, 12])
                        .on_press(Message::ResetInstructions)
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    space().width(Fill),
                    button(text(t!("Clear AI cache")).size(12))
                        .padding([6, 12])
                        .on_press(Message::ClearAiCache)
                        .style(move |_, s| ghost(p.muted, s)),
                ]
                .spacing(6)
                .into(),
            ],
        );
        column![choice, parallel, instructions].spacing(12).into()
    }

    fn steam_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let hint = if self.steam_saved {
            t!("Type a new key to replace the saved one; leave it empty to keep it.")
        } else {
            t!(
                "With your own Steam Web API key, the mod list also checks the Workshop's “Required items” of enabled mods, and suggested compatibility patches can be found on the Workshop. Get a key at steamcommunity.com/dev/apikey."
            )
        };
        self.group(
            p,
            t!("Steam Workshop"),
            vec![
                self.label(p, hint),
                self.label(p, t!("Steam Web API key")),
                {
                    let placeholder = t!("Steam Web API key");
                    text_input(&placeholder, &self.steam_key)
                        .on_input(Message::SteamKey)
                        .secure(true)
                        .padding([8, 12])
                        .width(Fill)
                        .style(move |_, s| input_field(p, s))
                        .into()
                },
                button(text(t!("Open the Steam Web API key page")).size(12))
                    .padding([6, 12])
                    .on_press(Message::OpenSteamKeyPage)
                    .style(move |_, s| pill(p.container_high, p.on_window, s))
                    .into(),
            ],
        )
    }

    fn backups_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        self.group(
            p,
            t!("Backups"),
            vec![
                self.label(
                    p,
                    t!("The load order and the merged patch are backed up before DrukhalManager changes them. The copies are kept here:"),
                ),
                container(text(self.backup_dir.display().to_string()).font(MONO).size(12))
                    .padding([8, 12])
                    .width(Fill)
                    .style(move |_| surface(p.container_low, p.on_window, 20.0))
                    .into(),
                button(text(t!("Open the backups folder")).size(12))
                    .padding([6, 12])
                    .on_press(Message::OpenBackups)
                    .style(move |_, s| pill(p.container_high, p.on_window, s))
                    .into(),
            ],
        )
    }

    fn updates_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let kind = drukhal_core::platform::install_kind();
        let mut rows = vec![
            text(version_line()).size(13).into(),
            text(t!("DrukhalManager")).size(18).into(),
            self.toggle(p, t!("Check for updates at startup"), self.check_at_startup, Message::CheckAtStartup),
            self.toggle(p, t!("Include test versions, which may have bugs"), self.prereleases, Message::Prereleases),
            row![
                text(if self.checking { t!("Asking GitHub…") } else { t!("Check for updates") })
                    .size(13)
                    .color(c(p.muted))
                    .width(Fill),
                button(text(t!("Check")).size(12))
                    .padding([6, 12])
                    .on_press_maybe((!self.checking).then_some(Message::CheckUpdates))
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
            ]
            .spacing(8)
            .align_y(iced::Center)
            .into(),
        ];
        if let Some(result) = &self.checked {
            match result {
                Ok(release) if update::is_newer(&release.version, update::CURRENT) => {
                    let title = if release.prerelease {
                        tf!("Test version {version} is available", version = &release.version)
                    } else {
                        tf!("Version {version} is available", version = &release.version)
                    };
                    rows.push(text(title).size(13).color(c(p.success)).into());
                    if !release.notes.is_empty() {
                        rows.push(
                            container(scrollable(text(release.notes.replace("**", "")).size(12)).height(140))
                                .padding(10)
                                .width(Fill)
                                .style(move |_| surface(p.container_low, p.on_window, 20.0))
                                .into(),
                        );
                    }
                    use drukhal_core::platform::InstallKind;
                    let install_label = match kind {
                        InstallKind::Flatpak if !release.prerelease => Some(t!("Update")),
                        InstallKind::WindowsInstaller if release.asset(update::INSTALLER_ASSET).is_some() => Some(t!("Install update")),
                        InstallKind::WindowsPortable if release.asset(update::PORTABLE_ASSET).is_some() => Some(t!("Install update")),
                        _ => None,
                    };
                    let mut actions = row![].spacing(6);
                    if let Some(label) = install_label {
                        actions = actions.push(
                            button(text(label).size(12).color(c(p.on_accent)))
                                .padding([6, 12])
                                .on_press(Message::InstallUpdate)
                                .style(move |_, s| pill(p.accent, p.on_accent, s)),
                        );
                    }
                    actions = actions
                        .push(
                            button(text(t!("Open release page")).size(12))
                                .padding([6, 12])
                                .on_press(Message::OpenRelease(release.url.clone()))
                                .style(move |_, s| pill(p.container_high, p.on_window, s)),
                        )
                        .push(
                            button(text(t!("Ignore this version")).size(12))
                                .padding([6, 12])
                                .on_press(Message::IgnoreVersion(release.version.clone()))
                                .style(move |_, s| ghost(p.muted, s)),
                        );
                    rows.push(actions.into());
                    if matches!(kind, InstallKind::LinuxPackage { .. } | InstallKind::Other) {
                        rows.push(text(t!("The Updates page shows how to update this install.")).size(12).color(c(p.muted)).into());
                    }
                }
                Ok(_) => rows.push(text(t!("DrukhalManager is up to date")).size(13).color(c(p.success)).into()),
                Err(e) => rows.push(text(e.as_str()).size(12).color(c(p.error)).into()),
            }
        }
        rows.push(
            button(text(t!("Open the releases on GitHub")).size(12))
                .padding([6, 12])
                .on_press(Message::OpenReleases)
                .style(move |_, s| pill(p.container_high, p.on_window, s))
                .into(),
        );
        self.group(p, t!("Updates"), rows)
    }
}

impl Draft {
    fn about_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let link = |label: String, message: Message| {
            button(text(label).size(12))
                .padding([6, 12])
                .on_press(message)
                .style(move |_, s| pill(p.container_high, p.on_window, s))
        };
        let about = self.group(
            p,
            t!("About DrukhalManager"),
            vec![
                text(t!("DrukhalManager")).size(18).into(),
                text(version_line()).size(13).into(),
                self.label(p, t!("Manage Stellaris mods and merge their conflicts")),
                self.label(p, t!("Made by Dukko. Released under the MIT License.")),
                row![link(t!("Website"), Message::OpenWebsite), link(t!("Report an Issue"), Message::OpenIssues)]
                    .spacing(6)
                    .into(),
                text(t!("A Fork Of")).size(13).color(c(p.accent)).into(),
                self.label(p, t!("Irony Mod Manager by Mario (bcssov), © 2020 Mario, MIT License")),
            ],
        );
        let troubleshooting = self.group(
            p,
            t!("Troubleshooting"),
            vec![
                self.label(
                    p,
                    t!("Paste the diagnostics into a bug report. They hold versions, the system and the end of the log, never keys or file contents."),
                ),
                row![
                    link(t!("Copy Diagnostics"), Message::CopyDiagnostics),
                    link(t!("Open Log Folder"), Message::OpenLogFolder)
                ]
                .spacing(6)
                .into(),
            ],
        );
        column![about, troubleshooting].spacing(14).into()
    }
}

fn appearance_page<'a>(p: &'a Palette) -> Element<'a, Message> {
    let swatch = |color: crate::palette::Rgb| container(space()).width(28).height(28).style(move |_| surface(color, color, 999.0)).into();
    container(
        column![
            text(t!("Colours")).size(15).color(c(p.accent)),
            text(tf!(
                "DrukhalManager follows the desktop's colours: {source}.",
                source = crate::source_name(&p.source)
            ))
            .size(13),
            row([p.accent, p.secondary, p.container_high, p.success, p.warning, p.error].map(swatch)).spacing(6),
            text(t!("A theme switch shows here at once; there's nothing to set."))
                .size(12)
                .color(c(p.muted)),
        ]
        .spacing(8),
    )
    .padding([14, 18])
    .width(Fill)
    .style(move |_| surface(p.container, p.on_window, RADIUS_MD))
    .into()
}

fn shortcuts_page<'a>(p: &'a Palette) -> Element<'a, Message> {
    let list = |title: String, items: &'static [Shortcut]| -> Element<'a, Message> {
        let rows = items.iter().map(|item| {
            row![
                text((item.label)()).size(13).width(Fill),
                container(text(item.keys).font(MONO).size(12))
                    .padding([3, 8])
                    .style(move |_| surface(p.container_low, p.on_window, 999.0)),
            ]
            .spacing(12)
            .align_y(iced::Center)
            .into()
        });
        container(column(std::iter::once(text(title).size(15).color(c(p.accent)).into()).chain(rows)).spacing(8))
            .padding([14, 20])
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 28.0))
            .into()
    };
    column![
        list(t!("General"), GENERAL_SHORTCUTS),
        list(t!("Load Order"), LOAD_ORDER_SHORTCUTS),
        list(t!("Conflicts"), CONFLICT_SHORTCUTS)
    ]
    .spacing(14)
    .into()
}

fn probe_ai_key(secret_kind: String) -> Task<Message> {
    if secret_kind == "openai-compatible:invalid" {
        return Task::none();
    }
    let kind_for_msg = secret_kind.clone();
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || drukhal_core::secrets::get(&secret_kind).ok().flatten().is_some_and(|k| !k.trim().is_empty()))
                .await
                .unwrap_or(false)
        },
        move |has| Message::AiKeyProbed(kind_for_msg.clone(), has),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    fn test_library(settings: Settings) -> Library {
        Library {
            user_dir: std::env::temp_dir().join(format!("drukhal-pref-user-{}", std::process::id())),
            backup_dir: std::env::temp_dir(),
            collections_path: std::env::temp_dir().join(format!("drukhal-pref-coll-{}.json", std::process::id())),
            settings_path: std::env::temp_dir().join(format!("drukhal-pref-set-{}.json", std::process::id())),
            game: None,
            settings,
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

    fn temp_settings_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drukhal-pref-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("settings.json")
    }

    fn keys(items: &[Shortcut]) -> Vec<&'static str> {
        items.iter().map(|i| i.keys).collect()
    }

    #[test]
    fn keys_are_unique_within_a_group() {
        for group in [GENERAL_SHORTCUTS, LOAD_ORDER_SHORTCUTS, CONFLICT_SHORTCUTS] {
            let mut seen = keys(group);
            seen.sort_unstable();
            seen.dedup();
            assert_eq!(seen.len(), group.len());
        }
    }

    #[test]
    fn conflict_keys_do_not_shadow_the_window_wide_ones() {
        let general = keys(GENERAL_SHORTCUTS);
        assert!(keys(CONFLICT_SHORTCUTS).iter().all(|k| !general.contains(k)));
    }

    #[test]
    fn provider_is_summarised_without_its_key() {
        assert_eq!(provider_summary(Kind::Claude, ai::OpenAiApi::ChatCompletions, "claude-x"), "Claude, claude-x");
        assert_eq!(provider_summary(Kind::Other, ai::OpenAiApi::Responses, "gpt-5"), "OpenAI Responses, gpt-5");
        assert_eq!(
            provider_summary(Kind::Other, ai::OpenAiApi::ChatCompletions, "qwen3"),
            "OpenAI-compatible, qwen3"
        );
    }

    #[test]
    fn saving_new_key_into_keyring_keeps_it_in_memory_and_strips_it_on_disk() {
        let path = temp_settings_path("new-key");
        let store = RefCell::new(HashMap::<String, String>::new());
        let current = Settings {
            provider: Provider::OpenAiCompatible {
                base_url: "https://api.example.com/v1".into(),
                model: "m1".into(),
                api_key: String::new(),
                api: ai::OpenAiApi::ChatCompletions,
            },
            ..Default::default()
        };
        let lib = test_library(current.clone());
        let mut draft = Draft::new(&lib);
        let _ = draft.update(&current, Message::ApiKey("  sk-new  ".into()));

        let saved = draft
            .save_to(
                &current,
                &path,
                |k| Ok(store.borrow().get(k).cloned()),
                |k, v| {
                    store.borrow_mut().insert(k.to_owned(), v.to_owned());
                    Ok(())
                },
            )
            .unwrap();

        assert!(saved.settings.key_in_keyring);
        assert_eq!(api_key(&saved.settings.provider), "sk-new");
        assert_eq!(
            store.borrow().get("openai-compatible:https://api.example.com").map(String::as_str),
            Some("sk-new")
        );
        assert!(!std::fs::read_to_string(&path).unwrap().contains("sk-new"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn editing_model_url_or_tabs_on_same_origin_preserves_keyring_and_file_keys() {
        let path = temp_settings_path("preserve-same-origin");
        let current_keyring = Settings {
            provider: Provider::OpenAiCompatible {
                base_url: "https://api.example.com/v1".into(),
                model: "m1".into(),
                api_key: "sk-kr".into(),
                api: ai::OpenAiApi::ChatCompletions,
            },
            key_in_keyring: true,
            ..Default::default()
        };
        let lib = test_library(current_keyring.clone());
        let mut draft = Draft::new(&lib);
        // Temporarily erase/edit URL back to same origin and switch tabs & back.
        let _ = draft.update(&current_keyring, Message::BaseUrl("https://".into()));
        let _ = draft.update(&current_keyring, Message::BaseUrl("https://api.example.com/v2".into()));
        let _ = draft.update(&current_keyring, Message::Model("m2".into()));
        let _ = draft.update(&current_keyring, Message::Kind(Kind::Claude));
        let _ = draft.update(&current_keyring, Message::Kind(Kind::Other));
        let _ = draft.update(&current_keyring, Message::BaseUrl("https://api.example.com/v2".into()));
        let _ = draft.update(&current_keyring, Message::Model("m2".into()));
        assert_eq!(draft.current_secret_kind(), draft.initial_secret_kind);

        let saved = draft.save_to(&current_keyring, &path, |_| Ok(None), |_, _| Ok(())).unwrap();
        assert!(saved.settings.key_in_keyring);
        assert_eq!(api_key(&saved.settings.provider), "sk-kr");
        assert_eq!(saved.settings.provider.model_name(), "m2");

        // File-backed key when keyring was unavailable must also survive unrelated edits.
        let current_file = Settings {
            provider: Provider::OpenAiCompatible {
                base_url: "http://localhost:11434/v1".into(),
                model: "qwen2".into(),
                api_key: "sk-file".into(),
                api: ai::OpenAiApi::ChatCompletions,
            },
            key_in_keyring: false,
            ..Default::default()
        };
        let lib_file = test_library(current_file.clone());
        let mut draft_file = Draft::new(&lib_file);
        let _ = draft_file.update(&current_file, Message::Model("qwen3".into()));
        let saved_file = draft_file.save_to(&current_file, &path, |_| Ok(None), |_, _| Ok(())).unwrap();
        assert!(!saved_file.settings.key_in_keyring);
        assert_eq!(api_key(&saved_file.settings.provider), "sk-file");
        assert!(std::fs::read_to_string(&path).unwrap().contains("sk-file"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn typing_key_before_editing_url_keeps_typed_key_and_origin_change_isolates_old_key() {
        let path = temp_settings_path("url-then-save");
        let current = Settings {
            provider: Provider::OpenAiCompatible {
                base_url: "https://old.example.com/v1".into(),
                model: "m1".into(),
                api_key: "sk-old".into(),
                api: ai::OpenAiApi::ChatCompletions,
            },
            key_in_keyring: true,
            ..Default::default()
        };
        let lib = test_library(current.clone());
        let mut draft = Draft::new(&lib);
        let _ = draft.update(&current, Message::ApiKey("sk-new-typed".into()));
        let _ = draft.update(&current, Message::BaseUrl("https://new.example.com/v1".into()));

        let store = RefCell::new(HashMap::from([(
            "openai-compatible:https://other.example.com".to_owned(),
            "sk-existing-other".to_owned(),
        )]));
        let saved = draft
            .save_to(
                &current,
                &path,
                |k| Ok(store.borrow().get(k).cloned()),
                |k, v| {
                    store.borrow_mut().insert(k.to_owned(), v.to_owned());
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(api_key(&saved.settings.provider), "sk-new-typed");
        assert_eq!(
            store.borrow().get("openai-compatible:https://new.example.com").map(String::as_str),
            Some("sk-new-typed")
        );

        // Switching to another origin without typing never carries old key, and picks up target origin's key if present.
        let mut draft_switch = Draft::new(&lib);
        let _ = draft_switch.update(&current, Message::BaseUrl("https://unrelated.example.com/v1".into()));
        let saved_empty = draft_switch
            .save_to(&current, &path, |k| Ok(store.borrow().get(k).cloned()), |_, _| Ok(()))
            .unwrap();
        assert!(!saved_empty.settings.key_in_keyring);
        assert_eq!(api_key(&saved_empty.settings.provider), "");

        let _ = draft_switch.update(&current, Message::BaseUrl("https://other.example.com/v1".into()));
        let saved_other = draft_switch
            .save_to(&current, &path, |k| Ok(store.borrow().get(k).cloned()), |_, _| Ok(()))
            .unwrap();
        assert!(saved_other.settings.key_in_keyring);
        assert_eq!(api_key(&saved_other.settings.provider), "sk-existing-other");

        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn toggling_openai_api_preserves_fields_and_saves_responses() {
        let path = temp_settings_path("toggle-openai-api");
        let current = Settings {
            provider: Provider::OpenAiCompatible {
                base_url: "http://100.64.0.1:8080/v1".into(),
                model: "gpt-5".into(),
                api_key: "sk-kr".into(),
                api: ai::OpenAiApi::ChatCompletions,
            },
            key_in_keyring: true,
            ..Default::default()
        };
        let lib = test_library(current.clone());
        let mut draft = Draft::new(&lib);
        let _ = draft.update(&current, Message::OpenAiApi(ai::OpenAiApi::Responses));
        assert_eq!(draft.base_url, "http://100.64.0.1:8080/v1");
        assert_eq!(draft.model, "gpt-5");

        let saved = draft.save_to(&current, &path, |_| Ok(None), |_, _| Ok(())).unwrap();
        assert_eq!(
            saved.settings.provider,
            Provider::OpenAiCompatible {
                base_url: "http://100.64.0.1:8080/v1".into(),
                model: "gpt-5".into(),
                api_key: "sk-kr".into(),
                api: ai::OpenAiApi::Responses,
            }
        );
        assert!(saved.settings.key_in_keyring);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn openrouter_with_responses_opens_as_other_and_round_trips() {
        let path = temp_settings_path("openrouter-responses");
        let current = Settings {
            provider: Provider::OpenAiCompatible {
                base_url: ai::OPENROUTER_URL.into(),
                model: "openai/gpt-5".into(),
                api_key: "sk-or".into(),
                api: ai::OpenAiApi::Responses,
            },
            key_in_keyring: true,
            ..Default::default()
        };
        let lib = test_library(current.clone());
        let draft = Draft::new(&lib);
        assert_eq!(draft.kind, Kind::Other);
        assert_eq!(draft.openai_api, ai::OpenAiApi::Responses);

        let saved = draft.save_to(&current, &path, |_| Ok(None), |_, _| Ok(())).unwrap();
        assert_eq!(saved.settings.provider, current.provider);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
