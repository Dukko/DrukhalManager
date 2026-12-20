// Release builds on Windows open without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! DrukhalManager's interface, in iced. Everything it shows and changes
//! comes from `drukhal-core`; this is the window around it.
//!
//! Two modes that don't overlap: **Mods** (the load order, collections,
//! launching) is for everyone; **Conflicts** is for those who merge. The
//! switch in the header is the only place they meet. Colours follow the
//! desktop (matugen's gtk.css, else Omarchy's theme), live.

#[macro_use]
extern crate drukhal_core;

mod behind_view;
mod bulk_view;
mod catalog_view;
mod clausewitz_highlight;
mod code_editor;
mod collections_view;
mod compat_patch_view;
mod conflicts_view;
mod crash_hunt_view;
mod external_tool;
mod file_merge_view;
mod fix_view;
mod game_update_view;
mod health_view;
mod housekeeping_view;
mod ignore_rules_view;
mod library;
mod logs_view;
mod merge_all_view;
mod mod_details;
mod mods_view;
mod notices;
mod order_check_view;
mod palette;
mod preferences_view;
mod saves_view;
mod script_check_view;
mod script_profile_view;
mod session;
mod smart_sort_view;
mod steam_access_view;
mod style;
mod tech_whiteboard_view;
mod thumbnails;
mod tool_ui;
mod updates_view;
mod whatif_view;

use std::path::PathBuf;
use std::time::SystemTime;

use drukhal_core::{diagnostics, platform, settings, update};
use iced::widget::{button, column, container, mouse_area, opaque, row, rule, space, stack, text, text_input, tooltip};
use iced::{Background, Color, Element, Fill, Shadow, Subscription, Task, Theme, Vector, keyboard, window};

use library::Library;
use palette::Palette;
use style::{MONO, RADIUS_LG, RADIUS_SM, SANS, TITLE, c, card, ghost, hairline, icon, icons, pill, surface};

fn main() -> iced::Result {
    // Before any UI, so the first string the app shows is translated too.
    drukhal_core::i18n::init();
    // The new version of a portable install finishing an update starts here
    // and never opens a window.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(result) = update::portable::finish_from_args(&args) {
        std::process::exit(i32::from(result.is_err()));
    }
    if args.first().map(String::as_str) == Some("validate") {
        std::process::exit(run_validate_cli(&args[1..]));
    }
    diagnostics::log!("app", "DrukhalManager {} started ({})", update::CURRENT, platform::install_kind().name());
    update::download::clean(&platform::cache_dir().join("updates"));
    iced::application(App::boot, App::update, App::view)
        .title(App::title)
        .theme(App::theme)
        .subscription(App::subscription)
        .font(include_bytes!("../data/fonts/GoogleSansFlex.ttf").as_slice())
        .font(include_bytes!("../data/fonts/FiraCode.ttf").as_slice())
        .font(include_bytes!("../data/fonts/DMSerifDisplay.ttf").as_slice())
        .font(include_bytes!("../data/fonts/Audiowide.ttf").as_slice())
        .default_font(SANS)
        .window(window::Settings {
            size: iced::Size::new(1320.0, 820.0),
            min_size: Some(iced::Size::new(960.0, 600.0)),
            exit_on_close_request: false,
            platform_specific: platform_window(),
            ..Default::default()
        })
        .run()
}

/// On Linux, the app id names the window for the desktop, which finds the
/// icon and the .desktop file by it.
fn fetch_workshop_signals_task(library: &Library) -> Task<Message> {
    let ids: Vec<u64> = library
        .state
        .mods
        .iter()
        .filter_map(|m| drukhal_core::mods::collections::steam_id_of(&m.id).or(m.descriptor.remote_file_id))
        .collect();
    if ids.is_empty() {
        return Task::none();
    }
    let game_version = library.game.as_ref().and_then(|g| g.version.clone());
    let game_codename = library.game.as_ref().and_then(|g| g.codename().map(str::to_owned));
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                use drukhal_core::mods::workshop_signals::{self, Cache};
                let cache_path = Cache::path();
                let mut cache = Cache::load(&cache_path);
                let now = workshop_signals::now_unix();
                let stale = cache.stale_ids(&ids, now);
                if stale.is_empty() {
                    return std::collections::HashMap::new();
                }
                match drukhal_core::paradox::workshop::item_metadata(&stale) {
                    Ok(fetched) if !fetched.is_empty() => {
                        cache.update(fetched, now);
                        let _ = cache.save(&cache_path);
                        cache.signals_for(game_version.as_deref(), game_codename.as_deref())
                    }
                    _ => std::collections::HashMap::new(),
                }
            })
            .await
            .unwrap_or_default()
        },
        Message::WorkshopSignalsFetched,
    )
}

fn platform_window() -> window::settings::PlatformSpecific {
    #[cfg(target_os = "linux")]
    return window::settings::PlatformSpecific {
        application_id: drukhal_core::APP_ID.to_owned(),
        ..Default::default()
    };
    #[cfg(not(target_os = "linux"))]
    window::settings::PlatformSpecific::default()
}

/// `--palette <file>` (a `gtk.css`, `colors.toml` or Omarchy theme folder
/// instead of the desktop's), `--screenshot <out.png>` (saves the first
/// frame and quits), `--mode mods|conflicts|health`.
struct Args {
    palette: Option<PathBuf>,
    screenshot: Option<PathBuf>,
    mode: Mode,
}

fn args() -> Args {
    let mut args = Args {
        palette: None,
        screenshot: None,
        mode: Mode::Mods,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--palette" => args.palette = it.next().map(PathBuf::from),
            "--screenshot" => args.screenshot = it.next().map(PathBuf::from),
            "--mode" => {
                args.mode = match it.next().as_deref() {
                    Some("conflicts") => Mode::Conflicts,
                    Some("health") => Mode::Health,
                    _ => Mode::Mods,
                }
            }
            _ => eprintln!("unknown argument {a}"),
        }
    }
    args
}

fn run_validate_cli(args: &[String]) -> i32 {
    let mut patch_dir: Option<PathBuf> = None;
    let mut check_freshness = true;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--patch" => patch_dir = it.next().map(PathBuf::from),
            "--no-freshness" => check_freshness = false,
            other if !other.starts_with('-') && patch_dir.is_none() => patch_dir = Some(PathBuf::from(other)),
            other => {
                eprintln!("unknown validate argument: {other}");
                return 2;
            }
        }
    }

    let (mut library, _) = Library::load();
    let custom_patch = patch_dir.is_some();
    let root = patch_dir.unwrap_or_else(|| library.patch_target().root(&library.user_dir));
    let mut ctx = if custom_patch {
        drukhal_core::merge::patch::ValidationContext {
            roots: check_freshness.then(|| library.stale_roots()),
            ..Default::default()
        }
    } else {
        library.validation_context()
    };
    if !check_freshness {
        ctx.roots = None;
    }
    let report = match drukhal_core::merge::patch::validate_dir_with_context(&root, &ctx) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("validate: failed to inspect {}: {e}", root.display());
            return 1;
        }
    };

    println!(
        "validate {}: {} script file(s), {} manifest merge(s)",
        root.display(),
        report.files_checked,
        report.merges_checked
    );
    for (heading, items) in [
        ("Brace/syntax errors", &report.brace_errors),
        ("Cross-file duplicate keys", &report.cross_file_duplicates),
        ("Misplaced FIOS/LIOS prefixes", &report.misplaced_prefixes),
        ("Redundant single-source merges", &report.redundant_merges),
        ("Single-mod overrides (info)", &report.single_source_overrides),
        ("Stale/drifted prints", &report.stale_prints),
        ("Intra-file duplicate keys (info)", &report.intra_file_duplicates),
    ] {
        if !items.is_empty() {
            println!("{heading} ({}):", items.len());
            for item in items {
                println!("  - {item}");
            }
        }
    }

    if report.is_ok() {
        println!("validate: PASS");
        0
    } else {
        eprintln!("validate: FAIL ({})", report.error_summary().unwrap_or_else(|| "errors found".into()));
        1
    }
}

/// The command palette's field, focused when it opens.
const COMMAND_INPUT: &str = "command-input";

/// Top-level application tabs: Mods, Conflicts, and Health.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Mods,
    Conflicts,
    Health,
}

/// Which tab is active inside the collapsible bottom workbench drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrawerTab {
    Logs,
    ScriptProfile,
    VanillaOverrides,
}

struct App {
    palette: Palette,
    fixed_palette: Option<PathBuf>,
    screenshot: Option<PathBuf>,
    mode: Mode,
    library: Library,
    mods: mods_view::State,
    /// The Find Compatibility Patches dialog, while open.
    patches: compat_patch_view::State,
    conflicts: conflicts_view::State,
    health: health_view::State,
    logs: logs_view::State,
    saves: saves_view::State,
    script: script_profile_view::State,
    crash: crash_hunt_view::State,
    updates: updates_view::State,
    /// The mods the game's version isn't covered by, while shown.
    game_update: game_update_view::State,
    /// How to let the Flatpak see Steam, while shown.
    steam_access: steam_access_view::State,
    /// The game's log was probably written since it was last read.
    log_changed: bool,
    /// The Problems list and its fix sheets, while open. Everything else is
    /// shut out while it is.
    fix: Option<fix_view::State>,
    /// A Merge All with AI: its sheet while shown, and its run if the sheet
    /// was closed while merging.
    merge_all: Option<merge_all_view::State>,
    /// The file merged object by object, while open.
    file_merge: Option<file_merge_view::State>,
    /// The game session started from here, until its files say it ended.
    watch: Option<session::Watch>,
    /// The last thing that happened, and whether it went wrong.
    notice: Option<(String, bool)>,
    /// Everything the status line said lately, behind the bell.
    history: notices::History,
    history_open: bool,
    drawer_open: bool,
    drawer_tab: DrawerTab,
    command: Option<CommandPalette>,
    /// The preferences sheet, while open.
    settings: Option<preferences_view::Draft>,
    /// Where the mouse is, for the dragged row.
    cursor: iced::Point,
    /// What waits for the player's answer about unsaved changes.
    pending: Option<Pending>,
    /// Whether to offer putting the active collection's load order back,
    /// since the game's no longer matches it.
    restore: bool,
}

/// What the unsaved changes are standing in the way of.
#[derive(Debug, Clone)]
enum Pending {
    Close,
    /// Switching collection, by the message that asked for it.
    Switch {
        name: String,
        message: mods_view::Message,
    },
    /// Putting the collection's load order back over the edited one.
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Save,
    Discard,
    Cancel,
}

/// Whether the answer lets what the unsaved changes held up go ahead.
/// Only Save runs `save`; its error means nothing goes ahead.
fn proceeds(choice: Choice, save: impl FnOnce() -> Result<String, String>) -> Result<bool, String> {
    match choice {
        Choice::Cancel => Ok(false),
        Choice::Discard => Ok(true),
        Choice::Save => save().map(|_| true),
    }
}

/// The collection a message switches to, if it switches.
fn switch_target(message: &mods_view::Message) -> Option<&str> {
    match message {
        mods_view::Message::SwitchCollection(name) | mods_view::Message::Collections(collections_view::Message::Switch(name)) => Some(name),
        _ => None,
    }
}

/// Whether a message swaps the active collection or its patch, which a
/// Merge All in progress must not have pulled from under it.
fn swaps_patch(message: &mods_view::Message) -> bool {
    matches!(
        message,
        mods_view::Message::SwitchCollection(_)
            | mods_view::Message::NewCollection
            | mods_view::Message::Collections(collections_view::Message::Switch(_) | collections_view::Message::MovePatch)
            | mods_view::Message::Housekeeping(housekeeping_view::Message::Restore(_))
    )
}

/// Whether a message changes the collections or the merged patch, which a
/// move of the patch to another folder must not have changed under it.
fn touches_patch(message: &Message) -> bool {
    use collections_view::Message as Collections;
    match message {
        Message::Mods(m) => {
            swaps_patch(m)
                || matches!(
                    m,
                    mods_view::Message::Collections(
                        Collections::Forget(_)
                            | Collections::New
                            | Collections::Duplicate
                            | Collections::Rename
                            | Collections::Delete
                            | Collections::Freeze
                            | Collections::Unfreeze
                            | Collections::Merge
                            | Collections::Import
                            | Collections::NameConfirmed
                            | Collections::Confirm
                            | Collections::MergeConfirmed
                            | Collections::ImportConfirmed
                    ) | mods_view::Message::Housekeeping(housekeeping_view::Message::BackupNow | housekeeping_view::Message::ReloadMods)
                        | mods_view::Message::ConfirmDelete
                )
        }
        Message::Patches(compat_patch_view::Message::ReloadMods) | Message::RestoreOrder | Message::Saves(saves_view::Message::ConfirmSwitch) => true,
        Message::Conflicts(conflicts_view::Message::SaveMerge | conflicts_view::Message::MergeSimple | conflicts_view::Message::MergeAll { .. }) => true,
        Message::Fix(fix_view::Message::Save) => true,
        // Keeps a collection and rewrites the load order.
        Message::GameUpdate(game_update_view::Message::Disable) => true,
        // Installing the update replaces the app; restarting quits it.
        Message::Updates(updates_view::Message::Restart | updates_view::Message::InstallUpdate | updates_view::Message::ConfirmInstall) => true,
        // Saving new folders reads the library again, forgetting the move.
        Message::Settings(preferences_view::Message::Save) => true,
        Message::Health(health_view::Message::Act(health_view::Action::SnapshotCollection)) => true,
        _ => false,
    }
}

/// What can be drawn over the page, from the top of the window down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layer {
    Pending,
    Command,
    History,
    SteamAccess,
    GameUpdate,
    FileMerge,
    MergeAll,
    Fix,
    Crash,
    Settings,
    Patches,
    /// None of the above: the page and its own sheets.
    Page,
}

/// Which of the layers are open. The order of `top` is the order they are
/// stacked in `App::view`, so Escape and the page's shortcuts agree with
/// what's on screen.
#[derive(Debug, Default, Clone, Copy)]
struct Open {
    pending: bool,
    command: bool,
    history: bool,
    steam_access: bool,
    game_update: bool,
    file_merge: bool,
    merge_all: bool,
    fix: bool,
    crash: bool,
    settings: bool,
    patches: bool,
}

impl Open {
    fn top(self) -> Layer {
        [
            (self.pending, Layer::Pending),
            (self.command, Layer::Command),
            (self.history, Layer::History),
            (self.steam_access, Layer::SteamAccess),
            (self.game_update, Layer::GameUpdate),
            (self.file_merge, Layer::FileMerge),
            (self.merge_all, Layer::MergeAll),
            (self.fix, Layer::Fix),
            (self.crash, Layer::Crash),
            (self.settings, Layer::Settings),
            (self.patches, Layer::Patches),
        ]
        .into_iter()
        .find_map(|(open, layer)| open.then_some(layer))
        .unwrap_or(Layer::Page)
    }
}

#[derive(Debug, Clone)]
enum Message {
    Palette(Palette),
    Mode(Mode),
    Mods(mods_view::Message),
    /// Ctrl and Shift, for Ctrl/Shift+click in the load order lists.
    Modifiers(keyboard::Modifiers),
    Patches(compat_patch_view::Message),
    Conflicts(conflicts_view::Message),
    Health(health_view::Message),
    Logs(logs_view::Message),
    Saves(saves_view::Message),
    Script(script_profile_view::Message),
    Crash(crash_hunt_view::Message),
    Updates(updates_view::Message),
    GameUpdate(game_update_view::Message),
    SteamAccess(steam_access_view::Message),
    Fix(fix_view::Message),
    MergeAll(merge_all_view::Message),
    FileMerge(file_merge_view::Message),
    OpenFix,
    CloseFix,
    /// The game started from here has ended, or left a crash report.
    SessionEnded {
        crashed: bool,
    },
    /// The game never showed up: the launch was cancelled, or it failed.
    SessionGaveUp,
    Cursor(iced::Point),
    /// The right button went down, after the cursor moved there.
    RightPressed,
    /// The left button came up, wherever it was.
    Released,
    Escape,
    /// A key nothing else took.
    Key(keyboard::Key, keyboard::Modifiers),
    OpenSettings,
    Settings(preferences_view::Message),
    /// The keyring answered at start-up, with the saved AI and Steam keys.
    /// The settings problem, if the settings file couldn't be read there.
    ApiKeyLoaded(Option<(Box<settings::Keyring>, Option<String>)>),
    WorkshopSignalsFetched(std::collections::HashMap<u64, drukhal_core::mods::workshop_signals::Signal>),
    OpenCommands,
    Command(String),
    CommandStep(isize),
    RunCommand(Command),
    CloseCommands,
    OpenModsPage(mods_view::View),
    OpenEncyclopedia,
    JumpToMod(usize),
    ToggleDrawer(Option<DrawerTab>),
    DismissNotice,
    CopyNotice,
    ToggleHistory,
    CloseHistory,
    ClearHistory,
    ForgetNotice(u64),
    CopyDiagnostics,
    Shot(window::Screenshot),
    CloseRequested,
    Unsaved(Choice),
    RestoreOrder,
    DismissRestore,
}

/// A command palette entry: what it does, as a message to run.
#[derive(Debug, Clone)]
struct Command {
    category: String,
    name: String,
    keys: &'static str,
    run: Box<Message>,
}

/// Live query and keyboard selection state for the `Ctrl+K` omni-bar palette.
#[derive(Debug, Clone, Default)]
struct CommandPalette {
    query: String,
    selected: usize,
}

impl App {
    fn boot() -> (Self, Task<Message>) {
        let args = args();
        let palette = match &args.palette {
            Some(p) => Palette::load(p).unwrap_or_default(),
            None => Palette::detect(),
        };
        let shot = match &args.screenshot {
            // Give the fonts and first layout a moment, then grab the frame.
            Some(_) => Task::future(async { tokio::time::sleep(std::time::Duration::from_millis(1200)).await })
                .then(|_| window::latest())
                .and_then(window::screenshot)
                .map(Message::Shot),
            None => Task::none(),
        };
        // The AI key lives in the keyring, not in settings.json. Without
        // this the app asks to set up AI merging again on every launch.
        // The keyring may prompt, so read it off the UI thread. The
        // settings are read the safe way, so a file that can't be read is
        // kept aside instead of being replaced by the defaults.
        let api_key = Task::perform(
            async {
                tokio::task::spawn_blocking(|| {
                    let (settings, problem) = settings::Settings::load_checked(&settings::path());
                    (settings.with_keyring(), problem)
                })
                .await
                .ok()
            },
            |found| Message::ApiKeyLoaded(found.map(|(keyring, problem)| (Box::new(keyring), problem))),
        );
        let (library, settings_problem) = Library::load();
        let mods = mods_view::State::new(&library);
        let logs = logs_view::State::new(&library);
        let saves = saves_view::State::new(&library);
        let script = script_profile_view::State::new(&library);
        let crash = crash_hunt_view::State::new();
        let updates = updates_view::State::new(&library);
        let mut app = Self {
            palette,
            fixed_palette: args.palette,
            screenshot: args.screenshot,
            mode: args.mode,
            library,
            mods,
            patches: compat_patch_view::State::new(),
            conflicts: conflicts_view::State::new(),
            health: health_view::State::new(),
            logs,
            saves,
            script,
            crash,
            updates,
            game_update: game_update_view::State::default(),
            steam_access: steam_access_view::State::default(),
            log_changed: false,
            fix: None,
            merge_all: None,
            file_merge: None,
            watch: None,
            notice: None,
            history: notices::History::default(),
            history_open: false,
            drawer_open: false,
            drawer_tab: DrawerTab::Logs,
            command: None,
            settings: None,
            cursor: iced::Point::ORIGIN,
            pending: None,
            restore: false,
        };
        app.restore = app.library.drifted_from_collection();
        let noticed = app.game_update.startup(&mut app.library);
        app.tell(noticed);
        // The settings couldn't be read: the file was kept aside, and the
        // user is told, so the defaults aren't mistaken for their own.
        if let Some(problem) = settings_problem {
            app.say(problem, true);
        }
        match update::pending::take_outcome() {
            Some(update::pending::Outcome::Updated(version)) => app.say(tf!("Updated to {version}", version = version), false),
            Some(update::pending::Outcome::Failed {
                version,
                log,
                error: Some(error),
            }) => app.say(
                tf!(
                    "The update to {version} didn't finish: {error}. See {log}",
                    version = version,
                    error = error,
                    log = log
                ),
                true,
            ),
            Some(update::pending::Outcome::Failed { version, log, error: None }) => {
                app.say(tf!("The update to {version} didn't finish; see {log}", version = version, log = log), true)
            }
            None => {}
        }
        if app.library.game.is_none() && platform::is_flatpak() {
            app.steam_access.open(&platform::home_dir());
        }
        if app.mode == Mode::Health {
            app.library.open_patch();
        }
        let scan = if app.mode == Mode::Conflicts {
            app.conflicts.scan(&app.library).map(Message::Conflicts)
        } else if app.mode == Mode::Health {
            app.health.refresh(&mut app.library).map(Message::Health)
        } else {
            Task::none()
        };
        // Updates at start-up, when the settings ask for it.
        let check = if app.library.settings.updates.check_at_startup {
            app.updates.update(&mut app.library, updates_view::Message::CheckNow).0.map(Message::Updates)
        } else {
            Task::none()
        };
        // Workshop mods without a picture get their Steam preview, once.
        thumbnails::clean_tmp();
        let previews = app.mods.prefetch_previews(&app.library).map(Message::Mods);
        // GTK checked the Workshop in the background at start-up and every
        // half hour, so "not downloaded yet" is up to date without a click.
        let workshop = app.updates.update(&mut app.library, updates_view::Message::AutoCheck).0.map(Message::Updates);
        let errors = app.mods.refresh_game_errors(&app.library, true).map(Message::Mods);
        // Zipped mods unpack in the background; what they hold shows once
        // the count comes back.
        let zips = app.mods.unpack_zips(&app.library).map(Message::Mods);
        // Public Workshop metadata signals (delisted, deprecation, version confirm).
        let ws_signals = fetch_workshop_signals_task(&app.library);
        (app, Task::batch([shot, scan, check, previews, workshop, errors, zips, api_key, ws_signals]))
    }

    fn title(&self) -> String {
        if self.library.state.dirty {
            format!("DrukhalManager — {} •", self.library.collections.active)
        } else {
            format!("DrukhalManager — {}", self.library.collections.active)
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let (saves, active) = (self.library.saves, self.library.collections.active.clone());
        let task = self.step(message);
        // A save from anywhere, or another collection, settles what the banner pointed out.
        if self.library.saves > saves || self.library.collections.active != active {
            self.restore = false;
        }
        // The errors credited to each mod follow the load order and the log.
        let log_changed = std::mem::take(&mut self.log_changed);
        if log_changed || Some(self.library.state.revision) != self.mods.errors_revision() {
            return Task::batch([task, self.mods.refresh_game_errors(&self.library, log_changed).map(Message::Mods)]);
        }
        task
    }

    fn step(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Palette(p) => self.palette = p,
            Message::Mode(_)
            | Message::OpenModsPage(_)
            | Message::OpenEncyclopedia
            | Message::JumpToMod(_)
            | Message::OpenSettings
            | Message::OpenCommands
            | Message::RunCommand(_)
                if self.fix.is_some() || self.file_merge.is_some() || self.merge_all.as_ref().is_some_and(merge_all_view::State::is_visible) => {}
            Message::Mods(m) if self.merge_all.is_some() && swaps_patch(&m) => self.say(t!("Wait for Merge All to finish or stop it first"), true),
            Message::Mods(m) if self.file_merge.is_some() && swaps_patch(&m) => self.say(t!("Close the file merge first"), true),
            Message::RestoreOrder | Message::Saves(saves_view::Message::ConfirmSwitch) | Message::GameUpdate(game_update_view::Message::Disable)
                if self.merge_all.is_some() =>
            {
                self.say(t!("Wait for Merge All to finish or stop it first"), true)
            }
            Message::RestoreOrder | Message::Saves(saves_view::Message::ConfirmSwitch) | Message::GameUpdate(game_update_view::Message::Disable)
                if self.file_merge.is_some() =>
            {
                self.say(t!("Close the file merge first"), true)
            }
            Message::Updates(updates_view::Message::InstallUpdate | updates_view::Message::Restart | updates_view::Message::ConfirmInstall)
                if self.merge_all.is_some() =>
            {
                self.say(t!("Wait for Merge All to finish or stop it first"), true)
            }
            Message::RunCommand(cmd) if self.library.moving_patch() && touches_patch(&cmd.run) => {
                self.say(t!("Wait for the merged patch to finish moving"), true)
            }
            m if self.library.moving_patch() && touches_patch(&m) => self.say(t!("Wait for the merged patch to finish moving"), true),
            Message::Mode(m) => {
                self.mode = m;
                self.command = None;
                // Conflicts describe the load order as it is now.
                if m == Mode::Conflicts {
                    if self.conflicts.view == conflicts_view::View::Lookup {
                        let _ = self.conflicts.open_view(&mut self.library, conflicts_view::View::Queue);
                    }
                    if self.conflicts.stale(&self.library) {
                        return self.conflicts.scan(&self.library).map(Message::Conflicts);
                    }
                }
                if m == Mode::Mods {
                    self.script.refresh(&self.library);
                }
                if m == Mode::Health {
                    self.library.open_patch();
                    return self.health.refresh(&mut self.library).map(Message::Health);
                }
            }
            Message::OpenModsPage(view) => {
                self.mode = Mode::Mods;
                self.command = None;
                self.mods.show(view);
                self.refresh_page();
            }
            Message::OpenEncyclopedia => {
                self.mode = Mode::Conflicts;
                self.command = None;
                return self
                    .conflicts
                    .open_view(&mut self.library, conflicts_view::View::Lookup)
                    .map(Message::Conflicts);
            }
            Message::JumpToMod(i) => {
                self.mode = Mode::Mods;
                self.command = None;
                self.mods.select_mod(&self.library, i);
            }
            Message::ToggleDrawer(tab) => {
                match tab {
                    Some(t) if !self.drawer_open || self.drawer_tab != t => {
                        self.drawer_open = true;
                        self.drawer_tab = t;
                    }
                    _ => self.drawer_open = !self.drawer_open,
                }
                if self.drawer_open {
                    match self.drawer_tab {
                        DrawerTab::Logs => self.logs.refresh(&self.library),
                        DrawerTab::ScriptProfile => self.script.refresh(&self.library),
                        DrawerTab::VanillaOverrides => {}
                    }
                }
            }
            Message::Modifiers(modifiers) => self.mods.modifiers(modifiers),
            Message::Conflicts(conflicts_view::Message::OpenProblems) => return self.update(Message::OpenFix),
            Message::Conflicts(conflicts_view::Message::MergeAll { title, items }) => {
                let Some(analysis) = self.library.analysis.clone() else { return Task::none() };
                if self.merge_all.is_some() {
                    return Task::none();
                }
                if self.file_merge.is_some() {
                    self.say(t!("Close the file merge first"), true);
                    return Task::none();
                }
                let picks: Vec<merge_all_view::Pick> = items
                    .iter()
                    .map(|item| match *item {
                        conflicts_view::Item::Object(i) => merge_all_view::Pick::Object(i),
                        conflicts_view::Item::File(i) => merge_all_view::Pick::File(i),
                    })
                    .collect();
                self.library.open_patch();
                let (state, task) = merge_all_view::State::open(&analysis, &self.library, title, &picks);
                self.merge_all = Some(state);
                self.refresh_merge_busy();
                return task.map(Message::MergeAll);
            }
            Message::Conflicts(conflicts_view::Message::MergeFile(i)) => {
                if self.file_merge.is_some() {
                    return Task::none();
                }
                if self.merge_all.is_some() {
                    self.say(t!("Wait for Merge All to finish or stop it first"), true);
                    return Task::none();
                }
                let Some(analysis) = self.library.analysis.clone() else { return Task::none() };
                self.library.open_patch();
                let Some((state, task)) = file_merge_view::State::open(&analysis, &self.library, i) else {
                    self.say(t!("This conflict is no longer in the scan"), true);
                    return Task::none();
                };
                self.file_merge = Some(state);
                self.refresh_merge_busy();
                return task.map(Message::FileMerge);
            }
            Message::Conflicts(m) => {
                let opens_menu = matches!(m, conflicts_view::Message::OpenMenuAt(..) | conflicts_view::Message::OpenEditMenu(..));
                let opens_behind_menu = matches!(m, conflicts_view::Message::Behind(behind_view::Message::OpenMenu(_)));
                let scanned = matches!(m, conflicts_view::Message::Scanned(..));
                let (task, notice) = self.conflicts.update(&mut self.library, m);
                if opens_menu {
                    self.conflicts.place_menu(self.cursor);
                }
                if opens_behind_menu {
                    self.conflicts.behind.place_menu(self.cursor);
                }
                self.tell(notice);
                // The profile is credited from this scan.
                if scanned {
                    self.script.refresh(&self.library);
                }
                return task.map(Message::Conflicts);
            }
            Message::Health(m) => {
                let (task, action) = self.health.update(&mut self.library, m);
                let extra = match action {
                    Some(health_view::Action::SnapshotCollection) => {
                        let base = tf!("{name} (backup)", name = self.library.collections.active.as_str());
                        let name = self.library.collections.unique_name(&base);
                        self.library.collections.add(&name, self.library.state.enabled_ids());
                        match self.library.save_collections().and_then(|()| self.library.backup_patch("health-snapshot")) {
                            Ok(()) => {
                                self.health.mark_snapshotted();
                                self.say(tf!("Saved collection snapshot “{name}”", name = name), false);
                            }
                            Err(e) => self.say(e, true),
                        }
                        Task::none()
                    }
                    Some(health_view::Action::OpenOutdatedMods) => {
                        self.mode = Mode::Mods;
                        self.mods.filter_outdated();
                        Task::none()
                    }
                    Some(health_view::Action::OpenUpdates) => {
                        self.mode = Mode::Mods;
                        self.updates.refresh(&self.library);
                        self.mods.show(mods_view::View::Updates);
                        Task::none()
                    }
                    Some(health_view::Action::OpenLogs) => {
                        self.mode = Mode::Mods;
                        self.logs.refresh(&self.library);
                        self.mods.show(mods_view::View::Logs);
                        Task::none()
                    }
                    Some(health_view::Action::OpenCrashHunt) => {
                        self.mode = Mode::Mods;
                        self.crash.open();
                        Task::none()
                    }
                    Some(health_view::Action::OpenPatch) => {
                        self.mode = Mode::Conflicts;
                        self.conflicts
                            .open_view(&mut self.library, conflicts_view::View::Patches)
                            .map(Message::Conflicts)
                    }
                    Some(health_view::Action::OpenPatchOutdated) => {
                        self.mode = Mode::Conflicts;
                        self.conflicts.open_patch_outdated(&mut self.library).map(Message::Conflicts)
                    }
                    Some(health_view::Action::OpenPatchFinding { object, file }) => {
                        self.mode = Mode::Conflicts;
                        self.conflicts.open_patch_entry(&mut self.library, object, file).map(Message::Conflicts)
                    }
                    Some(health_view::Action::OpenPatchFile(rel)) => {
                        if !drukhal_core::merge::patch::is_inside(&rel) {
                            self.say(t!("Cannot open a path outside the merged patch folder"), true);
                        } else {
                            let path = self.library.patch_target().root(&self.library.user_dir).join(&rel);
                            if let Err(e) = drukhal_core::platform::open(&path.to_string_lossy()) {
                                self.say(tf!("Could not open {file}: {error}", file = rel, error = e), true);
                            }
                        }
                        Task::none()
                    }
                    Some(health_view::Action::OpenPatchFolder) => {
                        let dir = self.library.patch_target().root(&self.library.user_dir);
                        if !dir.is_dir() {
                            self.say(t!("No merged patch yet"), true);
                        } else if let Err(e) = drukhal_core::platform::open(&dir.to_string_lossy()) {
                            self.say(tf!("Could not open the patch folder: {error}", error = e), true);
                        }
                        Task::none()
                    }
                    Some(health_view::Action::PinPatchLast) => match self.library.pin_patch_last() {
                        Ok(msg) => {
                            self.mods.settings_changed(&self.library);
                            self.say(msg, false);
                            self.health.run_patch_check(&mut self.library).map(Message::Health)
                        }
                        Err(e) => {
                            self.say(e, true);
                            Task::none()
                        }
                    },
                    Some(health_view::Action::FixPatchPrefixes) => match self.library.fix_patch_prefixes() {
                        Ok(n) => {
                            if n > 0 {
                                self.health.set_patch_undo_available(true);
                                self.conflicts.mark_patch_undo_available();
                            }
                            let msg = if n == 0 {
                                t!("No misplaced prefixes needed renaming")
                            } else {
                                tnf!("Fixed {count} misplaced patch prefix", "Fixed {count} misplaced patch prefixes", count = n)
                            };
                            self.say(msg, false);
                            self.health.run_patch_check(&mut self.library).map(Message::Health)
                        }
                        Err(e) => {
                            self.say(e, true);
                            Task::none()
                        }
                    },
                    Some(health_view::Action::PruneRedundant(entries)) => {
                        let acks: Vec<(String, String, Vec<drukhal_core::merge::patch::Print>)> = self
                            .library
                            .patch
                            .as_ref()
                            .map(|patch| {
                                entries
                                    .iter()
                                    .filter_map(|(object, _)| {
                                        let (cat, key) = object.as_ref()?;
                                        let m = patch.get(cat, key)?;
                                        if m.prints.iter().any(|p| p.mod_id == drukhal_core::merge::patch::VANILLA) {
                                            Some((cat.clone(), key.clone(), m.prints.clone()))
                                        } else {
                                            None
                                        }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        match self.library.remove_entries(&entries) {
                            Ok(msg) => {
                                for (cat, key, prints) in acks {
                                    let _ = self.library.ignore_with_prints(behind_view::ack_key(&cat, &key), prints);
                                }
                                self.health.set_patch_undo_available(true);
                                self.conflicts.mark_patch_undo_available();
                                self.say(msg, false);
                                self.health.run_patch_check(&mut self.library).map(Message::Health)
                            }
                            Err(e) => {
                                self.say(e, true);
                                Task::none()
                            }
                        }
                    }
                    Some(health_view::Action::RemovePatchFinding { object, file }) => match self.library.remove_merge(object.as_ref(), &file) {
                        Ok(msg) => {
                            self.health.set_patch_undo_available(true);
                            self.conflicts.mark_patch_undo_available();
                            self.say(msg, false);
                            self.health.run_patch_check(&mut self.library).map(Message::Health)
                        }
                        Err(e) => {
                            self.say(e, true);
                            Task::none()
                        }
                    },
                    Some(health_view::Action::UndoPatchChange) => match self.library.restore_latest_backup() {
                        Ok(msg) => {
                            self.health.set_patch_undo_available(false);
                            self.say(msg, false);
                            self.health.run_patch_check(&mut self.library).map(Message::Health)
                        }
                        Err(e) => {
                            self.say(e, true);
                            Task::none()
                        }
                    },
                    Some(health_view::Action::OpenBehind) => {
                        self.mode = Mode::Conflicts;
                        self.conflicts
                            .open_view(&mut self.library, conflicts_view::View::Behind)
                            .map(Message::Conflicts)
                    }
                    Some(health_view::Action::OpenScriptCheck) => {
                        self.mode = Mode::Conflicts;
                        self.conflicts
                            .open_view(&mut self.library, conflicts_view::View::Script)
                            .map(Message::Conflicts)
                    }
                    Some(health_view::Action::OpenVanillaFios) => {
                        self.mode = Mode::Conflicts;
                        self.conflicts.open_vanilla_fios(&mut self.library).map(Message::Conflicts)
                    }
                    Some(health_view::Action::ScanConflicts) => {
                        self.mode = Mode::Conflicts;
                        self.conflicts.scan(&self.library).map(Message::Conflicts)
                    }
                    None => Task::none(),
                };
                return Task::batch([task.map(Message::Health), extra]);
            }
            // A click can arrive in the same batch as the move before it,
            // after the menu opened at the old position: place it again.
            Message::RightPressed => {
                self.conflicts.place_menu(self.cursor);
                self.conflicts.behind.place_menu(self.cursor);
                self.mods.place_menu(self.cursor);
            }
            Message::Mods(m) => {
                let opens_menu = matches!(m, mods_view::Message::OpenMenu(_));
                let show_conflicts = match &m {
                    mods_view::Message::ShowConflicts(i) => self.library.state.mods.get(*i).map(|m| m.id.clone()),
                    _ => None,
                };
                if let mods_view::Message::Launch { resume } = m {
                    return self.launch(resume);
                }
                if matches!(m, mods_view::Message::FindPatches) {
                    let _ = self.mods.update(&mut self.library, mods_view::Message::CloseSortMenu);
                    return self.update(Message::Patches(compat_patch_view::Message::Open));
                }
                if matches!(m, mods_view::Message::OutdatedMods) {
                    return self.update(Message::GameUpdate(game_update_view::Message::Open { after_update: false }));
                }
                if matches!(m, mods_view::Message::OpenPreferences) {
                    return self.update(Message::OpenSettings);
                }
                if matches!(m, mods_view::Message::ReloadMods) {
                    return self.update(Message::Patches(compat_patch_view::Message::ReloadMods));
                }
                if matches!(m, mods_view::Message::Details(mod_details::Message::ReviewMerges)) {
                    return self.update(Message::Mode(Mode::Conflicts));
                }
                if let Some(name) = switch_target(&m)
                    && self.library.switch_loses_changes(name)
                {
                    self.pending = Some(Pending::Switch {
                        name: name.to_owned(),
                        message: m,
                    });
                    return Task::none();
                }
                let before = self.mods.page();
                let (task, notice) = self.mods.update(&mut self.library, m);
                if opens_menu {
                    self.mods.place_menu(self.cursor);
                }
                self.tell(notice);
                if self.mods.page() != before {
                    self.refresh_page();
                }
                if let Some(id) = show_conflicts {
                    // Show that mod's conflicts: switch pages and filter.
                    let filter = self.conflicts.filter_to_mod(&self.library, Some(id)).map(Message::Conflicts);
                    let switch = self.update(Message::Mode(Mode::Conflicts));
                    return Task::batch([task.map(Message::Mods), filter, switch]);
                }
                return task.map(Message::Mods);
            }
            Message::Patches(m) => {
                let reloaded = matches!(m, compat_patch_view::Message::ReloadMods);
                let (task, notice, effect) = self.patches.update(&mut self.library, m);
                self.tell(notice);
                if effect == compat_patch_view::Effect::OpenPreferences {
                    self.settings = Some(preferences_view::Draft::new(&self.library));
                }
                if reloaded {
                    // Reloading can change the mods' indexes under the views.
                    self.mods.settings_changed(&self.library);
                    // Unsaved edits would only look like drift.
                    self.restore = !self.library.state.dirty && self.library.drifted_from_collection();
                    if self.mode == Mode::Conflicts && self.conflicts.stale(&self.library) {
                        return Task::batch([task.map(Message::Patches), self.conflicts.scan(&self.library).map(Message::Conflicts)]);
                    }
                }
                return task.map(Message::Patches);
            }
            Message::Logs(m) => {
                if matches!(m, logs_view::Message::FindCrash) {
                    self.crash.open();
                    return Task::none();
                }
                let (task, notice) = self.logs.update(&mut self.library, m);
                self.tell(notice);
                return task.map(Message::Logs);
            }
            Message::Saves(m) => {
                let (effect, notice) = self.saves.update(&mut self.library, m);
                self.tell(notice);
                match effect {
                    saves_view::Effect::Launch { resume, force: true } => return self.begin_launch(resume),
                    saves_view::Effect::Launch { resume, force: false } => return self.launch(resume),
                    saves_view::Effect::None => {}
                }
            }
            Message::Script(m) => {
                let notice = self.script.update(&self.library, m);
                self.tell(notice);
            }
            Message::Crash(m) => {
                if matches!(m, crash_hunt_view::Message::Open) {
                    self.mode = Mode::Mods;
                }
                let (effect, notice) = self.crash.update(&mut self.library, m);
                self.tell(notice);
                if let crash_hunt_view::Effect::LaunchTest { started } = effect {
                    let played = self.library.played();
                    self.watch = Some(session::Watch { started, played, hunt: true });
                }
            }
            Message::Updates(m) => {
                // A finished restart still waits for Merge All: quitting now
                // would leave its half-written merges behind.
                if matches!(m, updates_view::Message::Restarted(Ok(()))) && self.merge_all.as_ref().is_some_and(merge_all_view::State::is_visible) {
                    self.say(t!("Wait for Merge All to finish or stop it first"), true);
                    return Task::none();
                }
                let (task, notice) = self.updates.update(&mut self.library, m);
                self.tell(notice);
                return task.map(Message::Updates);
            }
            Message::GameUpdate(m) => {
                let changed = matches!(
                    m,
                    game_update_view::Message::Disable | game_update_view::Message::MarkFine(_) | game_update_view::Message::MarkAllFine
                );
                let notice = self.game_update.update(&mut self.library, m);
                self.tell(notice);
                if changed {
                    self.library.recheck();
                    self.mods.settings_changed(&self.library);
                }
            }
            Message::SteamAccess(m) => {
                let (task, notice) = self.steam_access.update(m);
                self.tell(notice);
                return task.map(Message::SteamAccess);
            }
            Message::MergeAll(m) => {
                let Some(state) = &mut self.merge_all else { return Task::none() };
                let (task, events) = state.update(&mut self.library, m);
                let mut settings = false;
                for event in events {
                    match event {
                        merge_all_view::Event::Hidden => {}
                        merge_all_view::Event::Closed => self.merge_all = None,
                        merge_all_view::Event::SetUpAi => {
                            self.merge_all = None;
                            settings = true;
                        }
                        merge_all_view::Event::Notice(message, error) => self.say(message, error),
                    }
                }
                self.conflicts.set_merge_all_busy(self.merge_all.is_some());
                if settings {
                    return Task::batch([task.map(Message::MergeAll), self.update(Message::OpenSettings)]);
                }
                return task.map(Message::MergeAll);
            }
            Message::FileMerge(m) => {
                let Some(state) = &mut self.file_merge else { return Task::none() };
                let (task, events) = state.update(&mut self.library, m);
                let mut settings = false;
                for event in events {
                    match event {
                        file_merge_view::Event::Closed => self.file_merge = None,
                        file_merge_view::Event::SetUpAi => {
                            self.file_merge = None;
                            settings = true;
                        }
                        // The queue keeps its selection and shows the saved
                        // file as merged; no new scan is needed for that.
                        file_merge_view::Event::Saved(message) => {
                            self.file_merge = None;
                            self.say(message, false);
                        }
                    }
                }
                self.refresh_merge_busy();
                if settings {
                    return Task::batch([task.map(Message::FileMerge), self.update(Message::OpenSettings)]);
                }
                return task.map(Message::FileMerge);
            }
            Message::Fix(m) => {
                let Some(fix) = &mut self.fix else { return Task::none() };
                let (task, notice) = fix.update(&mut self.library, m);
                self.tell(notice);
                return task.map(Message::Fix);
            }
            Message::OpenFix if self.fix.is_none() => match &self.library.analysis {
                Some(analysis) => {
                    let state = fix_view::State::open(analysis);
                    if state.is_empty() {
                        self.say(t!("No file the game will misread was found"), false);
                    } else {
                        self.fix = Some(state);
                    }
                }
                None => self.say(t!("Scan the load order first"), true),
            },
            Message::OpenFix => {}
            Message::CloseFix => self.close_fix(),
            Message::SessionEnded { crashed } => return self.session_ended(crashed),
            Message::SessionGaveUp => {
                diagnostics::log!("game", "Stellaris didn't start within half an hour; stopped watching");
                self.watch = None;
            }
            Message::Cursor(at) => self.cursor = at,
            Message::Released => return self.update(Message::Mods(mods_view::Message::DragEnd)),
            Message::Escape => match self.top_layer() {
                Layer::Pending => self.pending = None,
                Layer::Command => self.command = None,
                Layer::History => self.close_history(),
                Layer::SteamAccess => {
                    self.steam_access.escape();
                }
                Layer::GameUpdate => {
                    self.game_update.escape();
                }
                Layer::FileMerge => return self.update(Message::FileMerge(file_merge_view::Message::Close)),
                Layer::MergeAll => return self.update(Message::MergeAll(merge_all_view::Message::Close)),
                Layer::Fix => {
                    if let Some(fix) = &mut self.fix {
                        if fix.fixing() {
                            let _ = fix.update(&mut self.library, fix_view::Message::Close);
                        } else {
                            self.close_fix();
                        }
                    }
                }
                Layer::Crash => {
                    self.crash.escape();
                }
                Layer::Settings => self.settings = None,
                Layer::Patches => {
                    // The compatibility patch dialog closed.
                    self.patches.escape();
                    let _ = self.library.save_settings();
                }
                Layer::Page => {
                    if self.crash.escape() || self.logs.escape() || self.saves.escape() {
                        // One of the Mods pages' sheets closed.
                    } else if self.mode == Mode::Conflicts {
                        let _ = self.conflicts.update(&mut self.library, conflicts_view::Message::CloseMenu);
                        let _ = self.conflicts.update(&mut self.library, conflicts_view::Message::CloseIgnore);
                        let _ = self.conflicts.update(&mut self.library, conflicts_view::Message::CloseSheet);
                    } else if self.mods.sorting() {
                        let _ = self.mods.update(&mut self.library, mods_view::Message::SortClose);
                    } else {
                        return self.update(Message::Mods(mods_view::Message::Escape));
                    }
                }
            },
            Message::Key(key, _modifiers) if self.command.is_some() => match key.as_ref() {
                keyboard::Key::Named(keyboard::key::Named::ArrowDown) => return self.update(Message::CommandStep(1)),
                keyboard::Key::Named(keyboard::key::Named::ArrowUp) => return self.update(Message::CommandStep(-1)),
                _ => {}
            },
            Message::Key(key, modifiers) if self.fix.is_some() => {
                let message = match key.as_ref() {
                    keyboard::Key::Character("s") if modifiers.command() => Some(fix_view::Message::Save),
                    keyboard::Key::Character("m") if modifiers.alt() => Some(fix_view::Message::AiAll),
                    _ => None,
                };
                if let Some(message) = message {
                    return self.update(Message::Fix(message));
                }
            }
            Message::Key(key, modifiers) => {
                if self.command.is_none()
                    && self.settings.is_none()
                    && self.mode == Mode::Mods
                    && matches!(key.as_ref(), keyboard::Key::Named(keyboard::key::Named::F5))
                {
                    return self.update(Message::Patches(compat_patch_view::Message::ReloadMods));
                }
                if self.command.is_none() && self.settings.is_none() && modifiers.command() && key.as_ref() == keyboard::Key::Character(",") {
                    return self.update(Message::OpenSettings);
                }
                if self.command.is_none()
                    && self.settings.is_none()
                    && self.mode == Mode::Conflicts
                    && self.pending.is_none()
                    && self.file_merge.is_none()
                    && !self.merge_all.as_ref().is_some_and(merge_all_view::State::is_visible)
                    && self.conflicts.view == conflicts_view::View::Behind
                    && !self.conflicts.behind.has_sheet()
                    && let Some(message) = behind_view::chord(key.as_ref(), modifiers)
                {
                    return self.update(Message::Conflicts(conflicts_view::Message::Behind(message)));
                }
                if self.command.is_none()
                    && self.settings.is_none()
                    && self.mode == Mode::Conflicts
                    && self.file_merge.is_none()
                    && !self.conflicts.has_sheet()
                    && modifiers.command()
                    && !modifiers.shift()
                    && !modifiers.alt()
                    && key.as_ref() == keyboard::Key::Character("b")
                {
                    return self.update(Message::Conflicts(conflicts_view::Message::ToggleQueue));
                }
                if self.command.is_none() && self.settings.is_none() && self.mode == Mode::Conflicts && self.file_merge.is_none() && !self.conflicts.has_sheet()
                {
                    // The chords work while typing in the merge; the single
                    // keys only where no text field has the keyboard.
                    let typing = self.conflicts.takes_text_input();
                    let message = conflicts_view::chord(key.as_ref(), modifiers).or_else(|| {
                        if typing || modifiers.command() || modifiers.alt() {
                            None
                        } else {
                            conflicts_view::plain_key(key.as_ref())
                        }
                    });
                    if let Some(message) = message.filter(|m| self.conflicts.accepts(m, typing)) {
                        return self.update(Message::Conflicts(message));
                    }
                }
                if self.top_layer() == Layer::Page
                    && (self.mode != Mode::Mods || self.mods.overlay(&self.library, &self.palette).is_none())
                    && modifiers.command()
                    && !modifiers.shift()
                    && !modifiers.alt()
                    && key.as_ref() == keyboard::Key::Character("f")
                {
                    match self.mode {
                        Mode::Mods => return self.mods.focus_search().map(Message::Mods),
                        Mode::Conflicts if !self.conflicts.has_sheet() => return self.conflicts.focus_search().map(Message::Conflicts),
                        Mode::Conflicts | Mode::Health => {}
                    }
                }
                if self.command.is_none() && self.settings.is_none() && self.mode == Mode::Mods && modifiers.command() {
                    let message = match key.as_ref() {
                        keyboard::Key::Character("s") => Some(mods_view::Message::Save),
                        keyboard::Key::Character("z") if modifiers.shift() => Some(mods_view::Message::Redo),
                        keyboard::Key::Character("z") => Some(mods_view::Message::Undo),
                        keyboard::Key::Named(keyboard::key::Named::Enter) => Some(mods_view::Message::Launch { resume: false }),
                        keyboard::Key::Named(keyboard::key::Named::ArrowUp) => Some(mods_view::Message::SelectStep(-1)),
                        keyboard::Key::Named(keyboard::key::Named::ArrowDown) => Some(mods_view::Message::SelectStep(1)),
                        keyboard::Key::Named(keyboard::key::Named::Space) => Some(mods_view::Message::ToggleSelected),
                        _ => None,
                    };
                    if let Some(message) = message {
                        return self.update(Message::Mods(message));
                    }
                }
                if self.top_layer() == Layer::Page
                    && self.mode == Mode::Mods
                    && self.mods.overlay(&self.library, &self.palette).is_none()
                    && modifiers.alt()
                    && !modifiers.command()
                {
                    use mods_view::Move;
                    let dir = match key.as_ref() {
                        keyboard::Key::Named(keyboard::key::Named::ArrowUp) => Some(Move::Up),
                        keyboard::Key::Named(keyboard::key::Named::ArrowDown) => Some(Move::Down),
                        keyboard::Key::Named(keyboard::key::Named::Home) => Some(Move::Top),
                        keyboard::Key::Named(keyboard::key::Named::End) => Some(Move::Bottom),
                        _ => None,
                    };
                    if let Some(dir) = dir {
                        return self.update(Message::Mods(mods_view::Message::MoveSelected(dir)));
                    }
                }
            }
            Message::WorkshopSignalsFetched(signals) => {
                if !signals.is_empty() {
                    self.library.set_workshop_signals(signals);
                }
            }
            Message::ApiKeyLoaded(found) => {
                let Some((found, problem)) = found else { return Task::none() };
                let moved = found.moved;
                self.library.apply_keyring(*found);
                if let Some(draft) = &mut self.settings {
                    draft.sync_from_keyring(&self.library.settings);
                }
                // The settings file couldn't be read here. The start-up
                // load may have found it first and said so already; this
                // is the other case.
                if let Some(problem) = problem {
                    self.say(problem, true);
                }
                if moved && let Err(e) = self.library.settings.save(&self.library.settings_path) {
                    diagnostics::log!("app", "Could not save the settings after moving keys to the keyring: {e}");
                }
            }
            Message::OpenSettings => {
                self.command = None;
                let draft = preferences_view::Draft::new(&self.library);
                let key = draft.load_steam_key();
                self.settings = Some(draft);
                return key.map(Message::Settings);
            }
            Message::Settings(preferences_view::Message::InstallUpdate) => {
                if let Some(release) = self.settings.as_ref().and_then(|d| d.checked_release().cloned()) {
                    self.updates.set_release(release);
                }
                self.settings = None;
                self.mode = Mode::Mods;
                let open = self.update(Message::Mods(mods_view::Message::View(mods_view::View::Updates)));
                let install = self.update(Message::Updates(updates_view::Message::InstallUpdate));
                return Task::batch([open, install]);
            }
            Message::Settings(m) => {
                let Some(draft) = &mut self.settings else { return Task::none() };
                let (result, task) = draft.update(&self.library.settings, m);
                match result {
                    None => {}
                    Some(Ok(None)) => self.settings = None,
                    Some(Ok(Some(saved))) => {
                        self.settings = None;
                        self.say(saved.notice, false);
                        if saved.reload {
                            // Other folders: read the game and the mods again.
                            let (mut library, problem) = Library::load();
                            let prev_key = match &saved.settings.provider {
                                drukhal_core::merge::ai::Provider::Anthropic { api_key, .. }
                                | drukhal_core::merge::ai::Provider::OpenAiCompatible { api_key, .. } => api_key.trim().to_owned(),
                            };
                            if drukhal_core::secrets::kind(&library.settings.provider) == drukhal_core::secrets::kind(&saved.settings.provider) {
                                library.settings.key_in_keyring = saved.settings.key_in_keyring;
                                let live_key = settings::api_key_mut(&mut library.settings.provider);
                                if live_key.trim().is_empty() && !prev_key.is_empty() {
                                    *live_key = prev_key;
                                }
                            }
                            self.library = library;
                            self.restore = self.library.drifted_from_collection();
                            self.mods = mods_view::State::new(&self.library);
                            self.conflicts = conflicts_view::State::new();
                            self.health = health_view::State::new();
                            self.script = script_profile_view::State::new(&self.library);
                            if let Some(problem) = problem {
                                self.say(problem, true);
                            }
                        } else {
                            self.library.settings = saved.settings;
                            self.mods.settings_changed(&self.library);
                        }
                    }
                    Some(Err(e)) => self.say(e, true),
                }
                return task.map(Message::Settings);
            }
            Message::OpenCommands => {
                self.command = Some(CommandPalette::default());
                return iced::widget::operation::focus(COMMAND_INPUT);
            }
            Message::Command(s) => {
                self.command = Some(CommandPalette { query: s, selected: 0 });
            }
            Message::CommandStep(delta) => {
                if let Some(palette) = &self.command {
                    let len = self.filtered_commands(&palette.query).len();
                    if len > 0
                        && let Some(palette) = &mut self.command
                    {
                        palette.selected = (palette.selected as isize + delta).rem_euclid(len as isize) as usize;
                    }
                }
            }
            Message::RunCommand(cmd) => {
                self.command = None;
                return self.update(*cmd.run);
            }
            Message::CloseCommands => self.command = None,
            Message::DismissNotice => self.notice = None,
            Message::CopyNotice => {
                if let Some((message, _)) = &self.notice {
                    return iced::clipboard::write(message.clone());
                }
            }
            Message::ToggleHistory if self.history_open => self.close_history(),
            Message::ToggleHistory => {
                self.history_open = true;
                self.history.mark_seen();
            }
            Message::CloseHistory => self.close_history(),
            Message::ClearHistory => self.history.clear(),
            Message::ForgetNotice(id) => self.history.dismiss(id),
            Message::CopyDiagnostics => {
                self.say(t!("Copied the diagnostics; paste them into your bug report"), false);
                return iced::clipboard::write(preferences_view::diagnostics_report(&self.library));
            }
            Message::CloseRequested if self.library.moving_patch() => self.say(t!("Wait for the merged patch to finish moving"), true),
            Message::CloseRequested => {
                if !self.library.state.dirty {
                    return iced::exit();
                }
                self.pending = Some(Pending::Close);
            }
            Message::Unsaved(choice) => return self.answer_unsaved(choice),
            Message::RestoreOrder => {
                if self.library.state.dirty {
                    self.pending = Some(Pending::Restore);
                } else {
                    self.restore_order();
                }
            }
            Message::DismissRestore => self.restore = false,
            Message::Shot(shot) => {
                if let Some(path) = self.screenshot.take() {
                    match image::save_buffer(&path, &shot.rgba, shot.size.width, shot.size.height, image::ColorType::Rgba8) {
                        Ok(()) => println!("saved {}", path.display()),
                        Err(e) => eprintln!("could not save {}: {e}", path.display()),
                    }
                    return iced::exit();
                }
            }
        }
        Task::none()
    }

    /// Neither bulk nor single-file merges start while either runs.
    fn refresh_merge_busy(&mut self) {
        self.conflicts.set_merge_all_busy(self.merge_all.is_some() || self.file_merge.is_some());
    }

    /// The topmost thing drawn over the page.
    fn top_layer(&self) -> Layer {
        Open {
            pending: self.pending.is_some(),
            command: self.command.is_some(),
            history: self.history_open,
            steam_access: self.steam_access.is_open(),
            game_update: self.game_update.is_open(),
            file_merge: self.file_merge.is_some(),
            merge_all: self.merge_all.as_ref().is_some_and(merge_all_view::State::is_visible),
            fix: self.fix.is_some(),
            crash: self.mode == Mode::Mods && self.crash.visible(),
            settings: self.settings.is_some(),
            patches: self.patches.is_open(),
        }
        .top()
    }

    /// Shows `text` in the status line and keeps it in the history.
    fn say(&mut self, text: String, error: bool) {
        self.history.push(&text, error, std::time::Instant::now());
        if self.history_open {
            self.history.mark_seen();
        }
        self.notice = Some((text, error));
    }

    fn close_history(&mut self) {
        self.history_open = false;
        self.history.mark_seen();
    }

    fn tell(&mut self, notice: Option<(String, bool)>) {
        if let Some((text, error)) = notice {
            self.say(text, error);
        }
    }

    fn restore_order(&mut self) {
        self.restore = false;
        let active = self.library.collections.active.clone();
        match self.library.activate_collection(&active) {
            Ok(saved) => self.say(saved, false),
            Err(e) => self.say(e, true),
        }
        self.mods.settings_changed(&self.library);
    }

    /// Carries on with what the unsaved changes held up, or drops it. A
    /// save that fails keeps everything as it was, with the error shown.
    fn answer_unsaved(&mut self, choice: Choice) -> Task<Message> {
        let Some(pending) = self.pending.take() else { return Task::none() };
        match proceeds(choice, || self.library.save()) {
            Ok(false) => return Task::none(),
            Ok(true) => {}
            Err(e) => {
                self.say(e, true);
                return Task::none();
            }
        }
        if choice == Choice::Discard {
            self.library.state.dirty = false;
        }
        match pending {
            Pending::Close => iced::exit(),
            Pending::Switch { message, .. } => self.update(Message::Mods(message)),
            Pending::Restore => {
                self.restore_order();
                Task::none()
            }
        }
    }

    /// Starts the game, asking first if continuing a save played with a
    /// different load order.
    fn launch(&mut self, resume: bool) -> Task<Message> {
        if resume && self.saves.open_confirm(&self.library) {
            return Task::none();
        }
        self.begin_launch(resume)
    }

    fn begin_launch(&mut self, resume: bool) -> Task<Message> {
        let started = SystemTime::now();
        let played = self.library.played();
        let hunt = self.crash.active();
        if !hunt {
            self.library.remember_session();
        }
        match self.library.launch(resume) {
            Ok(message) => {
                self.notice = None;
                if !message.is_empty() {
                    self.say(message, false);
                }
                self.watch = Some(session::Watch { started, played, hunt });
            }
            Err(e) => self.say(e, true),
        }
        self.updates.refresh(&self.library);
        Task::none()
    }

    /// After a session that started from here: records the save it made and
    /// says what errors the game logged about the mods.
    /// Closes the Problems list, stopping a fix still in flight.
    fn close_fix(&mut self) {
        if let Some(fix) = &mut self.fix {
            let _ = fix.update(&mut self.library, fix_view::Message::Close);
        }
        self.fix = None;
    }

    fn session_ended(&mut self, crashed: bool) -> Task<Message> {
        let Some(watch) = self.watch.take() else { return Task::none() };
        if watch.hunt {
            self.crash.ended(crashed);
            return Task::none();
        }
        self.library.record_session(watch.started, watch.played);
        self.log_changed = true;
        self.logs.refresh(&self.library);
        self.saves.refresh(&self.library);
        self.script.refresh(&self.library);
        self.updates.refresh(&self.library);
        let health_task = if self.mode == Mode::Health {
            self.health.refresh(&mut self.library).map(Message::Health)
        } else {
            Task::none()
        };
        let minutes = watch.started.elapsed().unwrap_or_default().as_secs() / 60;
        diagnostics::log!("game", "Stellaris {} after {minutes} min", if crashed { "crashed" } else { "exited" });
        // Only a log written by this session describes it.
        let log = drukhal_core::paradox::error_log::path(&self.library.user_dir);
        let fresh = std::fs::metadata(&log).and_then(|m| m.modified()).is_ok_and(|t| t >= watch.started);
        let report = if fresh { self.library.error_report() } else { Default::default() };
        let from_mods = report.mod_errors();
        if from_mods == 0 && !crashed {
            return health_task;
        }
        let patch: usize = report.groups.iter().find(|g| g.is_patch).map_or(0, |g| g.total());
        let mut title = match (crashed, from_mods) {
            (true, 0) => t!("Stellaris crashed"),
            (true, _) => tnf!(
                "Stellaris crashed and logged {count} error from your mods",
                "Stellaris crashed and logged {count} errors from your mods",
                count = from_mods
            ),
            (false, _) => tnf!(
                "Stellaris logged {count} error from your mods",
                "Stellaris logged {count} errors from your mods",
                count = from_mods
            ),
        };
        if patch > 0 {
            title.push_str(&tnf!(", {count} from the merged patch", ", {count} from the merged patch", count = patch));
        }
        self.say(title, crashed);
        if crashed {
            self.mods.show(mods_view::View::Logs);
        }
        health_task
    }

    /// Reads the page that was just opened again, since it may have changed
    /// while another was showing.
    fn refresh_page(&mut self) {
        match self.mods.page() {
            mods_view::View::Logs => self.logs.refresh(&self.library),
            mods_view::View::Saves => self.saves.refresh(&self.library),
            mods_view::View::ScriptProfile => self.script.refresh(&self.library),
            mods_view::View::Updates => self.updates.refresh(&self.library),
            _ => {}
        }
    }

    /// The palette's changes, from a watcher thread, the shortcuts, the
    /// mouse for dragging, and the game session while one is watched.
    fn subscription(&self) -> Subscription<Message> {
        let palette = Subscription::run_with(self.fixed_palette.clone(), |fixed| {
            let fixed = fixed.clone();
            iced::stream::channel(4, async move |mut out: iced::futures::channel::mpsc::Sender<Message>| {
                let (tx, rx) = std::sync::mpsc::channel();
                let Ok(_watcher) = palette::watch(fixed, move |p| drop(tx.send(p))) else {
                    return;
                };
                loop {
                    match rx.try_recv() {
                        Ok(p) => drop(out.try_send(Message::Palette(p))),
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            })
        });
        let keys = keyboard::listen().filter_map(|event| {
            let keyboard::Event::KeyPressed {
                key, modifiers, physical_key, ..
            } = event
            else {
                return None;
            };
            let key = conflicts_view::normalized(&key, physical_key, modifiers);
            match key.as_ref() {
                keyboard::Key::Character("k") if modifiers.command() => Some(Message::OpenCommands),
                keyboard::Key::Character("1") if modifiers.command() => Some(Message::OpenModsPage(mods_view::View::LoadOrder)),
                keyboard::Key::Character("2") if modifiers.command() => Some(Message::Mode(Mode::Conflicts)),
                keyboard::Key::Character("3") if modifiers.command() => Some(Message::Mode(Mode::Health)),
                keyboard::Key::Character("4") if modifiers.command() => Some(Message::OpenEncyclopedia),
                keyboard::Key::Character("j") if modifiers.command() => Some(Message::ToggleDrawer(None)),
                keyboard::Key::Named(keyboard::key::Named::Escape) => Some(Message::Escape),
                _ => Some(Message::Key(key.clone(), modifiers)),
            }
        });
        // Button messages don't carry modifiers, so keep Ctrl and Shift
        // from every key press and release for click selection.
        let modifiers = keyboard::listen().filter_map(|event| match event {
            keyboard::Event::KeyPressed { modifiers, .. } | keyboard::Event::KeyReleased { modifiers, .. } => Some(Message::Modifiers(modifiers)),
            _ => None,
        });
        let mouse = iced::event::listen_with(|event, _, _| match event {
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => Some(Message::Cursor(position)),
            iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => Some(Message::Released),
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Right)) => Some(Message::RightPressed),
            _ => None,
        });
        let close = window::close_requests().map(|_| Message::CloseRequested);
        let workshop_timer = iced::time::every(std::time::Duration::from_secs(30 * 60)).map(|_| Message::Updates(updates_view::Message::AutoCheck));
        let memes = if self.mode == Mode::Conflicts {
            self.conflicts.subscription(&self.library).map(Message::Conflicts)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            palette,
            keys,
            modifiers,
            mouse,
            close,
            workshop_timer,
            memes,
            session::subscription(self.watch.clone(), &self.library.user_dir),
        ])
    }

    fn theme(&self) -> Theme {
        let p = &self.palette;
        Theme::custom(
            "Desktop",
            iced::theme::Palette {
                background: c(p.window),
                text: c(p.on_window),
                primary: c(p.accent),
                success: c(p.success),
                warning: c(p.warning),
                danger: c(p.error),
            },
        )
    }

    fn view(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let body: Element<'_, Message> = match self.mode {
            Mode::Mods => match self.mods.page() {
                mods_view::View::Logs => self.logs.view(&self.library, p).map(Message::Logs),
                mods_view::View::Saves => self.saves.view(&self.library, p).map(Message::Saves),
                mods_view::View::ScriptProfile => self.script.view(&self.library, p).map(Message::Script),
                mods_view::View::Updates => self.updates.view(&self.library, p).map(Message::Updates),
                _ => self.mods.body(&self.library, p).map(Message::Mods),
            },
            Mode::Conflicts => self.conflicts.view(&self.library, p).map(Message::Conflicts),
            Mode::Health => {
                let summary = self.health_summary();
                self.health.view(&summary, p).map(Message::Health)
            }
        };
        let center: Element<'_, Message> = if self.drawer_open {
            column![container(body).width(Fill).height(Fill), self.bottom_drawer()]
                .spacing(8)
                .width(Fill)
                .height(Fill)
                .into()
        } else {
            container(body).width(Fill).height(Fill).into()
        };
        let workspace = row![self.activity_bar(), center].spacing(10).height(Fill);
        let mut page = column![self.header()].spacing(8).padding([8, 10]);
        if self.restore {
            page = page.push(self.restore_banner());
        }
        let page = page.push(workspace).push(self.status_bar());
        let main = container(page).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 0.0));
        let mut layers = stack![main];
        if self.mode == Mode::Conflicts
            && let Some(overlay) = self.conflicts.overlay(&self.library, p)
        {
            layers = layers.push(overlay.map(Message::Conflicts));
        }
        if self.mode == Mode::Mods
            && let Some(name) = self.mods.dragging(&self.library)
        {
            // The dragged mod follows the cursor. An outline, not a shadow:
            // the software renderer leaves a shadow's trail behind.
            let ghost = container(row![icon(icons::DRAG, 16, p.on_window), text(name).size(14)].spacing(8).align_y(iced::Center))
                .padding([8, 14])
                .style(move |_| container::Style {
                    border: iced::Border {
                        radius: 14.0.into(),
                        width: 1.5,
                        color: c(p.accent),
                    },
                    ..surface(p.secondary, p.on_window, 14.0)
                });
            layers = layers.push(
                iced::widget::pin(ghost)
                    .x(self.cursor.x + 12.0)
                    .y(self.cursor.y - 18.0)
                    .width(Fill)
                    .height(Fill),
            );
        }
        if self.mode == Mode::Mods
            && let Some(overlay) = self.mods.overlay(&self.library, p)
        {
            layers = layers.push(overlay.map(Message::Mods));
        }
        if let Some(overlay) = self.patches.overlay(&self.library, p) {
            layers = layers.push(overlay.map(Message::Patches));
        }
        if let Some(draft) = &self.settings {
            layers = layers.push(draft.view(p).map(Message::Settings));
        }
        if self.mode == Mode::Mods && self.crash.visible() {
            layers = layers.push(self.crash.overlay(&self.library, p).map(Message::Crash));
        }
        if let Some(fix) = &self.fix {
            let back = button(text(t!("Close")).size(14))
                .padding([10, 18])
                .on_press(Message::CloseFix)
                .style(move |_, s| ghost(p.on_window, s));
            let list = column![row![space().width(Fill), back], fix.view(&self.library, p).map(Message::Fix)].spacing(8);
            layers = layers.push(opaque(
                container(list)
                    .padding(12)
                    .width(Fill)
                    .height(Fill)
                    .style(move |_| surface(p.window, p.on_window, 0.0)),
            ));
            if let Some(overlay) = fix.overlay(p) {
                layers = layers.push(overlay.map(Message::Fix));
            }
        }
        if let Some(merge_all) = self.merge_all.as_ref().filter(|m| m.is_visible()) {
            layers = layers.push(opaque(merge_all.view(p).map(Message::MergeAll)));
        }
        if let Some(file_merge) = &self.file_merge {
            layers = layers.push(opaque(file_merge.view(p).map(Message::FileMerge)));
        }
        if let Some(overlay) = self.game_update.overlay(p) {
            layers = layers.push(overlay.map(Message::GameUpdate));
        }
        if let Some(overlay) = self.steam_access.overlay(p) {
            layers = layers.push(overlay.map(Message::SteamAccess));
        }
        if self.history_open {
            layers = layers.push(self.history_panel());
        }
        if let Some(palette) = &self.command {
            layers = layers.push(self.commands(palette));
        }
        if let Some(pending) = &self.pending {
            layers = layers.push(self.unsaved_sheet(pending));
        }
        layers.into()
    }

    /// The game's load order isn't the active collection's: offers putting
    /// the collection's back.
    fn restore_banner(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let message = tf!(
            "The game's load order doesn't match the collection “{collection}”. Something else changed it, like the Paradox Launcher.",
            collection = self.library.collections.active.as_str()
        );
        container(
            row![
                text(message).size(13).width(Fill),
                button(text(t!("Restore")).size(13).color(c(p.on_accent)))
                    .padding([6, 14])
                    .on_press(Message::RestoreOrder)
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
                button(text(t!("Dismiss")).size(13))
                    .padding([6, 14])
                    .on_press(Message::DismissRestore)
                    .style(move |_, s| ghost(p.on_window, s)),
            ]
            .spacing(10)
            .align_y(iced::Center),
        )
        .padding([8, 14])
        .width(Fill)
        .style(move |_| surface(p.container_high, p.on_window, 14.0))
        .into()
    }

    /// Save, discard or keep going, for the unsaved load order.
    fn unsaved_sheet(&self, pending: &Pending) -> Element<'_, Message> {
        let p = &self.palette;
        let body = match pending {
            Pending::Close => t!("The load order has unsaved changes. Unsaved changes will be lost if you close."),
            Pending::Restore => tf!(
                "“{collection}” will replace the load order, which has unsaved changes. Save them first?",
                collection = self.library.collections.active.as_str()
            ),
            Pending::Switch { name, .. } => tf!(
                "“{current}” has unsaved changes. Save them before switching to “{next}”?",
                current = self.library.collections.active.as_str(),
                next = name.as_str()
            ),
        };
        let card = container(
            column![
                text(t!("Save Changes?")).size(20),
                text(body).size(13),
                row![
                    space().width(Fill),
                    button(text(t!("Cancel")).size(14))
                        .padding([10, 18])
                        .on_press(Message::Unsaved(Choice::Cancel))
                        .style(move |_, s| ghost(p.on_window, s)),
                    button(text(t!("Discard")).size(14).color(c(p.error)))
                        .padding([10, 18])
                        .on_press(Message::Unsaved(Choice::Discard))
                        .style(move |_, s| ghost(p.error, s)),
                    button(text(t!("Save")).size(14).color(c(p.on_accent)))
                        .padding([10, 18])
                        .on_press(Message::Unsaved(Choice::Save))
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8),
            ]
            .spacing(14),
        )
        .padding(22)
        .width(520)
        .style(move |_| container::Style {
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                offset: Vector::new(0.0, 12.0),
                blur_radius: 40.0,
            },
            ..surface(p.container_high, p.on_window, 26.0)
        });
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
            ..Default::default()
        }))
        .on_press(Message::Unsaved(Choice::Cancel));
        stack![scrim, container(opaque(card)).center(Fill)].into()
    }

    /// Dedicated 52px Activity Bar on the far left of the window across all modes.
    fn activity_bar(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let is_mods = |v: mods_view::View| self.mode == Mode::Mods && self.mods.page() == v;
        let is_encyclopedia = self.mode == Mode::Conflicts && self.conflicts.view == conflicts_view::View::Lookup;
        let is_conflicts = self.mode == Mode::Conflicts && !is_encyclopedia;
        let is_health = self.mode == Mode::Health;

        let act_btn =
            |glyph: &'static [u8], tip: String, active: bool, badge: Option<(String, palette::Rgb, palette::Rgb)>, msg: Message| -> Element<'_, Message> {
                let fg = if active { p.on_accent } else { p.muted };
                let btn = button(container(icon(glyph, 19, fg)).center(Fill))
                    .width(40)
                    .height(40)
                    .padding(0)
                    .on_press(msg)
                    .style(move |_, s| if active { pill(p.accent, p.on_accent, s) } else { ghost(p.on_window, s) });
                let face: Element<'_, Message> = if let Some((label, bg, text_fg)) = badge {
                    let chip = container(text(label).size(10).color(c(text_fg)))
                        .padding([1, 4])
                        .style(move |_| surface(bg, text_fg, 999.0));
                    stack![btn, container(chip).width(40).align_x(iced::alignment::Horizontal::Right)].into()
                } else {
                    btn.into()
                };
                tooltip(
                    face,
                    container(text(tip).size(12))
                        .padding([5, 10])
                        .style(move |_| surface(p.container_high, p.on_window, RADIUS_SM)),
                    tooltip::Position::Right,
                )
                .into()
            };

        let stale = self.library.stale.iter().filter(|s| !s.untracked).count();
        let conflict_badge = (stale > 0).then(|| (stale.to_string(), p.warning, p.on_warning));
        let updates_count = self.updates.workshop_update_count();
        let updates_badge = (updates_count > 0).then(|| (updates_count.to_string(), p.accent, p.on_accent));
        let unseen = self.history.unseen();
        let bell_badge = (unseen > 0).then(|| {
            let label = if unseen > 99 { "99+".to_owned() } else { unseen.to_string() };
            (label, p.accent, p.on_accent)
        });

        let top_group = column![
            act_btn(
                icons::LIST,
                t!("Load Order (Ctrl+1)"),
                is_mods(mods_view::View::LoadOrder),
                None,
                Message::OpenModsPage(mods_view::View::LoadOrder),
            ),
            act_btn(
                icons::COLLECTIONS,
                t!("Collections"),
                is_mods(mods_view::View::Collections),
                None,
                Message::OpenModsPage(mods_view::View::Collections),
            ),
            act_btn(
                icons::WARNING,
                t!("Conflicts (Ctrl+2)"),
                is_conflicts,
                conflict_badge,
                Message::Mode(Mode::Conflicts),
            ),
            act_btn(
                icons::SEARCH,
                t!("Game Encyclopedia & Tech Tree (Ctrl+4)"),
                is_encyclopedia,
                None,
                Message::OpenEncyclopedia,
            ),
            act_btn(icons::OK, t!("Health & Pre-Flight (Ctrl+3)"), is_health, None, Message::Mode(Mode::Health)),
            act_btn(
                icons::TOOLS,
                t!("Housekeeping"),
                is_mods(mods_view::View::Housekeeping),
                None,
                Message::OpenModsPage(mods_view::View::Housekeeping),
            ),
            act_btn(
                icons::REFRESH,
                t!("Updates"),
                is_mods(mods_view::View::Updates),
                updates_badge,
                Message::OpenModsPage(mods_view::View::Updates),
            ),
        ]
        .spacing(4)
        .align_x(iced::Center);

        let mut bottom_group = column![
            act_btn(
                icons::SAVE,
                t!("Saves"),
                is_mods(mods_view::View::Saves),
                None,
                Message::OpenModsPage(mods_view::View::Saves),
            ),
            act_btn(
                icons::INFO,
                t!("Game Logs"),
                is_mods(mods_view::View::Logs),
                None,
                Message::OpenModsPage(mods_view::View::Logs),
            ),
        ]
        .spacing(4)
        .align_x(iced::Center);
        if let Some(label) = script_profile_view::profile_label(&self.library.user_dir) {
            bottom_group = bottom_group.push(act_btn(
                icons::TOOLS,
                label,
                is_mods(mods_view::View::ScriptProfile),
                None,
                Message::OpenModsPage(mods_view::View::ScriptProfile),
            ));
        }
        bottom_group = bottom_group
            .push(act_btn(icons::BELL, t!("Notifications"), self.history_open, bell_badge, Message::ToggleHistory))
            .push(act_btn(
                icons::SETTINGS,
                t!("Preferences (Ctrl+,)"),
                self.settings.is_some(),
                None,
                Message::OpenSettings,
            ));

        let divider = rule::horizontal(1).style(move |_| rule::Style {
            color: hairline(p),
            radius: 0.0.into(),
            fill_mode: rule::FillMode::Full,
            snap: true,
        });

        container(column![top_group, space().height(Fill), divider, bottom_group].spacing(8).align_x(iced::Center))
            .width(56)
            .height(Fill)
            .padding([8, 6])
            .style(move |_| card(p))
            .into()
    }

    /// Permanent split status bar: library/conflict summary on the left,
    /// dismissible notice pill (with real Copy button) and Undo/Redo on the right.
    fn status_bar(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let summary = text(match self.mode {
            Mode::Mods => self.mods.status(&self.library),
            Mode::Conflicts => self.conflicts.status_line(&self.library),
            Mode::Health => self.health.status(&self.health_summary()),
        })
        .size(12)
        .color(c(p.muted));

        let mut right = row![].spacing(8).align_y(iced::Center);
        let fios_count = self
            .conflicts
            .vanilla_fios()
            .iter()
            .filter(|item| !self.library.merged(&item.category, &item.key))
            .count();
        let drawer_label = if fios_count > 0 {
            tf!("Drawer · {count} override", count = fios_count)
        } else {
            t!("Drawer (Ctrl+J)")
        };
        right = right.push(
            button(text(drawer_label).size(11).color(c(if self.drawer_open { p.on_window } else { p.muted })))
                .padding([3, 8])
                .on_press(Message::ToggleDrawer(None))
                .style(move |_, s| {
                    if self.drawer_open {
                        pill(p.secondary, p.on_window, s)
                    } else {
                        ghost(p.on_window, s)
                    }
                }),
        );
        if let Some((message, error)) = &self.notice {
            let tone = if *error { p.error } else { p.on_window };
            let notice_pill = container(
                row![
                    text(message.as_str()).size(12).color(c(tone)),
                    button(text(t!("Copy")).size(11).color(c(p.muted)))
                        .padding([2, 6])
                        .on_press(Message::CopyNotice)
                        .style(move |_, s| ghost(p.on_window, s)),
                    button(text("✕").size(11).color(c(p.muted)))
                        .padding([2, 6])
                        .on_press(Message::DismissNotice)
                        .style(move |_, s| ghost(p.on_window, s)),
                ]
                .spacing(6)
                .align_y(iced::Center),
            )
            .padding([3, 10])
            .style(move |_| container::Style {
                border: iced::Border {
                    radius: RADIUS_SM.into(),
                    width: 1.0,
                    color: if *error { c(p.error) } else { hairline(p) },
                },
                ..surface(p.container, p.on_window, RADIUS_SM)
            });
            right = right.push(notice_pill);
        }
        if self.mode == Mode::Mods {
            right = right
                .push(
                    button(text(t!("Undo")).size(11))
                        .padding([3, 8])
                        .on_press_maybe(self.library.state.can_undo().then_some(Message::Mods(mods_view::Message::Undo)))
                        .style(move |_, s| pill(p.container, p.on_window, s)),
                )
                .push(
                    button(text(t!("Redo")).size(11))
                        .padding([3, 8])
                        .on_press_maybe(self.library.state.can_redo().then_some(Message::Mods(mods_view::Message::Redo)))
                        .style(move |_, s| pill(p.container, p.on_window, s)),
                );
        }
        row![summary, space().width(Fill), right].spacing(12).align_y(iced::Center).into()
    }

    /// Collapsible bottom workbench drawer for inspecting Game Logs, Script
    /// Profile, or Vanilla Overrides without leaving Load Order or Conflicts.
    fn bottom_drawer(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let tab_btn = |tab: DrawerTab, label: String| -> Element<'_, Message> {
            let on = self.drawer_tab == tab;
            button(text(label).size(12).color(c(if on { p.on_window } else { p.muted })))
                .padding([4, 10])
                .on_press(Message::ToggleDrawer(Some(tab)))
                .style(move |_, s| if on { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
                .into()
        };
        let fios_items: Vec<&drukhal_core::merge::vanilla_fios::VanillaWinsFios> = self
            .conflicts
            .vanilla_fios()
            .iter()
            .filter(|item| !self.library.merged(&item.category, &item.key))
            .collect();
        let mut tabs = row![tab_btn(DrawerTab::Logs, t!("Game Logs"))].spacing(4).align_y(iced::Center);
        if script_profile_view::profile_label(&self.library.user_dir).is_some() {
            tabs = tabs.push(tab_btn(DrawerTab::ScriptProfile, t!("Script Profile")));
        }
        tabs = tabs.push(tab_btn(
            DrawerTab::VanillaOverrides,
            tf!("Vanilla Overrides ({count})", count = fios_items.len()),
        ));

        let head = row![
            tabs,
            space().width(Fill),
            button(text(t!("Hide")).size(12).color(c(p.muted)))
                .padding([4, 10])
                .on_press(Message::ToggleDrawer(None))
                .style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center);

        let content: Element<'_, Message> = match self.drawer_tab {
            DrawerTab::Logs => self.logs.view(&self.library, p).map(Message::Logs),
            DrawerTab::ScriptProfile => self.script.view(&self.library, p).map(Message::Script),
            DrawerTab::VanillaOverrides => {
                if fios_items.is_empty() {
                    container(
                        text(t!("No mod objects are being overridden by vanilla in first-file-wins folders."))
                            .size(12)
                            .color(c(p.muted)),
                    )
                    .padding(12)
                    .into()
                } else {
                    let rows = column(fios_items.iter().take(25).map(|item| {
                        row![
                            text(format!("{}/{}", item.category, item.key)).font(MONO).size(12).width(Fill),
                            text(item.mod_name.as_str()).size(12).color(c(p.warning)),
                            text(item.mod_file.as_str()).font(MONO).size(11).color(c(p.muted)),
                        ]
                        .spacing(10)
                        .align_y(iced::Center)
                        .into()
                    }))
                    .spacing(6);
                    column![
                        row![
                            text(t!("Vanilla files load first in these folders, silently overriding the mod copy."))
                                .size(12)
                                .color(c(p.muted))
                                .width(Fill),
                            button(text(t!("Inspect & Fix")).size(12).color(c(p.on_accent)))
                                .padding([5, 12])
                                .on_press(Message::Health(health_view::Message::Act(health_view::Action::OpenVanillaFios)))
                                .style(move |_, s| pill(p.accent, p.on_accent, s)),
                        ]
                        .spacing(8)
                        .align_y(iced::Center),
                        iced::widget::scrollable(rows).height(Fill),
                    ]
                    .spacing(8)
                    .padding(6)
                    .into()
                }
            }
        };

        container(column![head, container(content).width(Fill).height(Fill)].spacing(6))
            .padding([8, 10])
            .width(Fill)
            .height(220)
            .style(move |_| card(p))
            .into()
    }

    fn header(&self) -> Element<'_, Message> {
        iced::widget::responsive(move |size| self.header_bar(size.width))
            .height(iced::Length::Shrink)
            .into()
    }

    /// Compact 44px Command Omni-bar header: wordmark + collection switcher on
    /// the left, clickable Ctrl+K omni-bar in the center, contextual actions on
    /// the right.
    fn header_bar(&self, width: f32) -> Element<'_, Message> {
        let p = &self.palette;
        let problems = (self.mode == Mode::Conflicts)
            .then(|| {
                self.library
                    .analysis
                    .as_deref()
                    .map(|a| fix_view::State::pending(a, &self.library))
                    .filter(|&n| n > 0)
            })
            .flatten();
        let merging = self.merge_all.as_ref().filter(|m| m.is_running() && !m.is_visible()).and_then(|m| m.progress());
        let crowded = 1040.0 + if problems.is_some() { 160.0 } else { 0.0 } + if merging.is_some() { 260.0 } else { 0.0 };
        let stacked = width < crowded;
        let tight = !stacked && width < 1360.0;

        let title = text("Drukhal").font(TITLE).size(20);
        let collection = button(style::centered(
            row![
                icon(icons::COLLECTIONS, 14, p.muted),
                text(&self.library.collections.active).size(13),
                text("▾").size(11).color(c(p.muted)),
            ]
            .spacing(6)
            .align_y(iced::Center),
            34.0,
        ))
        .padding([0, 10])
        .on_press(Message::OpenModsPage(mods_view::View::Collections))
        .style(move |_, s| pill(p.container, p.on_window, s));

        let omni_hint = if tight {
            t!("Jump to mod or command…")
        } else {
            t!("Jump to mod, conflict, or command…")
        };
        let omni = button(
            row![
                icon(icons::SEARCH, 14, p.muted),
                text(omni_hint).size(12).color(c(p.muted)).width(Fill),
                container(text("Ctrl+K").font(MONO).size(11).color(c(p.muted)))
                    .padding([2, 6])
                    .style(move |_| surface(p.container, p.muted, 6.0)),
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .padding([6, 10])
        .width(Fill)
        .on_press(Message::OpenCommands)
        .style(move |_, s| {
            let mut st = pill(p.window.mix(p.container_low, 0.5), p.on_window, s);
            st.border = iced::Border {
                radius: RADIUS_SM.into(),
                width: 1.0,
                color: if matches!(s, button::Status::Hovered) { c(p.accent) } else { hairline(p) },
            };
            st
        });
        let omni_box = container(omni).max_width(480).width(Fill);

        let mut actions: Element<'_, Message> = match self.mode {
            Mode::Mods => self.mods.header_actions(&self.library, p, tight).map(Message::Mods),
            Mode::Conflicts => self.conflicts.header_actions(p, tight).map(Message::Conflicts),
            Mode::Health => self.health.header_actions(p).map(Message::Health),
        };
        if let Some(problems) = problems {
            let label = tnf!("{count} problem", "{count} problems", count = problems);
            let button = button(row![icon(icons::WARNING, 15, p.warning), text(label).size(13)].spacing(6).align_y(iced::Center))
                .padding([8, 12])
                .on_press(Message::OpenFix)
                .style(move |_, s| pill(p.container_high, p.on_window, s));
            actions = row![button, actions].spacing(8).align_y(iced::Center).into();
        }
        if let Some((done, total)) = merging {
            let label = tf!("Merging {done} of {total}…", done = done, total = total);
            let reopen = button(row![icon(icons::AI, 15, p.accent), text(label).size(13)].spacing(6).align_y(iced::Center))
                .padding([8, 12])
                .on_press(Message::MergeAll(merge_all_view::Message::Reopen))
                .style(move |_, s| pill(p.container_high, p.on_window, s));
            let stop = button(text(t!("Stop")).size(13))
                .padding([8, 12])
                .on_press(Message::MergeAll(merge_all_view::Message::Stop))
                .style(move |_, s| ghost(p.on_window, s));
            actions = row![row![reopen, stop].spacing(4).align_y(iced::Center), actions]
                .spacing(8)
                .align_y(iced::Center)
                .into();
        }

        let inner: Element<'_, Message> = if stacked {
            column![
                row![title, collection, omni_box].spacing(10).align_y(iced::Center),
                row![space().width(Fill), actions].align_y(iced::Center),
            ]
            .spacing(6)
            .into()
        } else {
            row![title, collection, omni_box, actions].spacing(10).align_y(iced::Center).into()
        };
        container(inner).padding([6, 10]).width(Fill).style(move |_| card(p)).into()
    }

    /// The notices the status line has said, newest first, as a card under
    /// the bell.
    fn history_panel(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let now = std::time::Instant::now();
        let entries = self.history.entries();
        let clear = button(text(t!("Clear All")).size(12))
            .padding([4, 10])
            .on_press_maybe((!entries.is_empty()).then_some(Message::ClearHistory))
            .style(move |_, s| ghost(p.on_window, s));
        let head = row![text(t!("Notifications")).size(16), space().width(Fill), clear].align_y(iced::Center);
        let body: Element<'_, Message> = if entries.is_empty() {
            text(t!("No notifications")).size(13).color(c(p.muted)).into()
        } else {
            let list = column(entries.iter().map(|entry| {
                let mut when = notices::age(now.duration_since(entry.at));
                if entry.count > 1 {
                    when.push_str(&tnf!(" · {count} time", " · {count} times", count = entry.count));
                }
                let tone = if entry.error { p.error } else { p.on_window };
                row![
                    column![text(entry.text.as_str()).size(13).color(c(tone)), text(when).size(11).color(c(p.muted))]
                        .spacing(2)
                        .width(Fill),
                    button(text(t!("Dismiss")).size(12))
                        .padding([4, 10])
                        .on_press(Message::ForgetNotice(entry.id))
                        .style(move |_, s| ghost(p.muted, s)),
                ]
                .spacing(8)
                .align_y(iced::Center)
                .into()
            }))
            .spacing(10)
            .padding(iced::Padding {
                right: 12.0,
                ..iced::Padding::ZERO
            });
            iced::widget::scrollable(list).height(iced::Length::Shrink).into()
        };
        let card = container(column![head, body].spacing(12))
            .padding(16)
            .width(400)
            .max_height(520)
            .style(move |_| container::Style {
                shadow: Shadow {
                    color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                    offset: Vector::new(0.0, 12.0),
                    blur_radius: 40.0,
                },
                ..surface(p.container_high, p.on_window, 20.0)
            });
        let scrim = mouse_area(container(space()).width(Fill).height(Fill)).on_press(Message::CloseHistory);
        stack![
            scrim,
            container(opaque(card)).width(Fill).align_right(Fill).padding(iced::Padding {
                top: 68.0,
                right: 12.0,
                ..iced::Padding::ZERO
            })
        ]
        .into()
    }

    /// Unified cross-mode command list with current-mode actions ranked first.
    fn command_list(&self) -> Vec<Command> {
        let mods_cmd = |name: String, keys: &'static str, m: mods_view::Message| Command {
            category: t!("Mods"),
            name,
            keys,
            run: Box::new(Message::Mods(m)),
        };
        let conflicts_cmd = |name: String, keys: &'static str, m: conflicts_view::Message| Command {
            category: t!("Conflicts"),
            name,
            keys,
            run: Box::new(Message::Conflicts(m)),
        };

        let mut mods_list = vec![
            mods_cmd(t!("Launch Stellaris"), "Ctrl Enter", mods_view::Message::Launch { resume: false }),
            mods_cmd(t!("Continue last save"), "", mods_view::Message::Launch { resume: true }),
            Command {
                category: t!("Mods"),
                name: t!("Go to Load Order"),
                keys: "Ctrl 1",
                run: Box::new(Message::OpenModsPage(mods_view::View::LoadOrder)),
            },
            Command {
                category: t!("Mods"),
                name: t!("Go to Collections"),
                keys: "",
                run: Box::new(Message::OpenModsPage(mods_view::View::Collections)),
            },
            Command {
                category: t!("Mods"),
                name: t!("Show game errors"),
                keys: "",
                run: Box::new(Message::OpenModsPage(mods_view::View::Logs)),
            },
            Command {
                category: t!("Mods"),
                name: t!("Saves"),
                keys: "",
                run: Box::new(Message::OpenModsPage(mods_view::View::Saves)),
            },
            Command {
                category: t!("Mods"),
                name: t!("Script performance"),
                keys: "",
                run: Box::new(Message::OpenModsPage(mods_view::View::ScriptProfile)),
            },
            Command {
                category: t!("Mods"),
                name: t!("Mod updates"),
                keys: "",
                run: Box::new(Message::OpenModsPage(mods_view::View::Updates)),
            },
            Command {
                category: t!("Mods"),
                name: t!("Go to Housekeeping"),
                keys: "",
                run: Box::new(Message::OpenModsPage(mods_view::View::Housekeeping)),
            },
            mods_cmd(t!("Mods not updated for this game…"), "", mods_view::Message::OutdatedMods),
            mods_cmd(t!("Save load order"), "Ctrl S", mods_view::Message::Save),
            mods_cmd(t!("Undo"), "Ctrl Z", mods_view::Message::Undo),
            mods_cmd(t!("Redo"), "Ctrl Shift Z", mods_view::Message::Redo),
            mods_cmd(t!("New collection from this load order"), "", mods_view::Message::NewCollection),
            Command {
                category: t!("Mods"),
                name: t!("Find Compatibility Patches…"),
                keys: "",
                run: Box::new(Message::Patches(compat_patch_view::Message::Open)),
            },
            Command {
                category: t!("Mods"),
                name: t!("Find the crashing mod"),
                keys: "",
                run: Box::new(Message::Crash(crash_hunt_view::Message::Open)),
            },
            Command {
                category: t!("Mods"),
                name: t!("Check for a DrukhalManager update"),
                keys: "",
                run: Box::new(Message::Updates(updates_view::Message::CheckNow)),
            },
            Command {
                category: t!("Mods"),
                name: t!("Reload mods"),
                keys: "F5",
                run: Box::new(Message::Patches(compat_patch_view::Message::ReloadMods)),
            },
            mods_cmd(t!("Smart Sort…"), "", mods_view::Message::OpenSort),
            mods_cmd(t!("What-If & Disabled Risk…"), "", mods_view::Message::WhatIf(whatif_view::Message::Open)),
            mods_cmd(t!("Rename collection…"), "", mods_view::Message::Collections(collections_view::Message::Rename)),
            mods_cmd(
                t!("Duplicate collection…"),
                "",
                mods_view::Message::Collections(collections_view::Message::Duplicate),
            ),
            mods_cmd(t!("Merge into One Mod…"), "", mods_view::Message::Collections(collections_view::Message::Merge)),
            mods_cmd(
                t!("Move the merged patch"),
                "",
                mods_view::Message::Collections(collections_view::Message::MovePatch),
            ),
            mods_cmd(
                t!("Import a collection…"),
                "",
                mods_view::Message::Collections(collections_view::Message::Import),
            ),
            mods_cmd(
                t!("Export this collection…"),
                "",
                mods_view::Message::Collections(collections_view::Message::Export),
            ),
            mods_cmd(
                t!("Repair descriptors"),
                "",
                mods_view::Message::Housekeeping(housekeeping_view::Message::OpenRepair),
            ),
            mods_cmd(t!("Unused mods"), "", mods_view::Message::Housekeeping(housekeeping_view::Message::OpenUnused)),
            mods_cmd(
                t!("Merged patch backups"),
                "",
                mods_view::Message::Housekeeping(housekeeping_view::Message::OpenBackups),
            ),
            mods_cmd(t!("DLCs"), "", mods_view::Message::Housekeeping(housekeeping_view::Message::OpenDlcs)),
            mods_cmd(
                t!("Mod requirements"),
                "",
                mods_view::Message::Housekeeping(housekeeping_view::Message::OpenRequirements),
            ),
        ];
        for coll in &self.library.collections.list {
            if coll.name != self.library.collections.active {
                mods_list.push(mods_cmd(
                    tf!("Switch to {name}", name = coll.name.as_str()),
                    "",
                    mods_view::Message::SwitchCollection(coll.name.clone()),
                ));
            }
        }

        let conflicts_list = vec![
            Command {
                category: t!("Conflicts"),
                name: t!("Go to Conflicts"),
                keys: "Ctrl 2",
                run: Box::new(Message::Mode(Mode::Conflicts)),
            },
            Command {
                category: t!("Catalog"),
                name: t!("Open Catalog"),
                keys: "Ctrl 4",
                run: Box::new(Message::OpenEncyclopedia),
            },
            conflicts_cmd(t!("Open Tech Tree Whiteboard"), "", conflicts_view::Message::OpenWhiteboard),
            conflicts_cmd(t!("Toggle queue"), "Ctrl B", conflicts_view::Message::ToggleQueue),
            conflicts_cmd(t!("Rescan"), "Ctrl R", conflicts_view::Message::Scan),
            conflicts_cmd(t!("Merge with AI"), "Alt M", conflicts_view::Message::MergeAi),
            conflicts_cmd(t!("Use It Anyway"), "Ctrl Y", conflicts_view::Message::UseAiAnyway),
            conflicts_cmd(t!("Merge every simple conflict"), "", conflicts_view::Message::MergeSimple),
            conflicts_cmd(t!("Show the merged patch"), "", conflicts_view::Message::View(conflicts_view::View::Patches)),
            conflicts_cmd(
                t!("Objects the game update changed"),
                "",
                conflicts_view::Message::View(conflicts_view::View::Behind),
            ),
            conflicts_cmd(t!("Check the load order"), "", conflicts_view::Message::View(conflicts_view::View::Order)),
            conflicts_cmd(t!("Check the scripts"), "", conflicts_view::Message::View(conflicts_view::View::Script)),
            Command {
                category: t!("Conflicts"),
                name: t!("Fix files the game will misread…"),
                keys: "",
                run: Box::new(Message::OpenFix),
            },
            conflicts_cmd(t!("Save merge"), "Alt S", conflicts_view::Message::SaveMerge),
            conflicts_cmd(t!("Undo Last Step"), "Alt Z", conflicts_view::Message::Undo),
            conflicts_cmd(t!("Merge Tool…"), "Alt E", conflicts_view::Message::MergeTool),
            conflicts_cmd(t!("Take change"), "Alt T", conflicts_view::Message::TakeChange),
            conflicts_cmd(t!("Copy This Over"), "Alt C", conflicts_view::Message::CopyOver),
            conflicts_cmd(t!("Next change"), "Alt Down", conflicts_view::Message::StepChange(1)),
            conflicts_cmd(t!("Previous change"), "Alt Up", conflicts_view::Message::StepChange(-1)),
            conflicts_cmd(t!("Next block"), "Alt ]", conflicts_view::Message::StepBlock(1)),
            conflicts_cmd(t!("Previous block"), "Alt [", conflicts_view::Message::StepBlock(-1)),
            conflicts_cmd(t!("Add above"), "Alt A", conflicts_view::Message::ApplyFocused(conflicts_view::Op::Above)),
            conflicts_cmd(t!("Add below"), "Alt B", conflicts_view::Message::ApplyFocused(conflicts_view::Op::Below)),
            conflicts_cmd(t!("Replace"), "Alt R", conflicts_view::Message::ApplyFocused(conflicts_view::Op::Replace)),
            conflicts_cmd(
                t!("Use the Left Version"),
                "Alt Left",
                conflicts_view::Message::UseVersion(conflicts_view::Side::Left),
            ),
            conflicts_cmd(
                t!("Use the Right Version"),
                "Alt Right",
                conflicts_view::Message::UseVersion(conflicts_view::Side::Right),
            ),
            conflicts_cmd(t!("Next conflict"), "Alt PgDn", conflicts_view::Message::Step(1)),
            conflicts_cmd(t!("Previous conflict"), "Alt PgUp", conflicts_view::Message::Step(-1)),
            conflicts_cmd(t!("Ignore this conflict…"), "Alt I", conflicts_view::Message::OpenIgnore),
            conflicts_cmd(t!("Edit ignore rules…"), "", conflicts_view::Message::OpenRules),
            conflicts_cmd(t!("Show ignored conflicts"), "", conflicts_view::Message::View(conflicts_view::View::Ignored)),
        ];

        let health_list = vec![
            Command {
                category: t!("Health"),
                name: t!("Go to Health"),
                keys: "Ctrl 3",
                run: Box::new(Message::Mode(Mode::Health)),
            },
            Command {
                category: t!("Health"),
                name: t!("Run Health Check"),
                keys: "",
                run: Box::new(Message::Health(health_view::Message::RunPatchCheck)),
            },
            Command {
                category: t!("Health"),
                name: t!("Snapshot Collection"),
                keys: "",
                run: Box::new(Message::Health(health_view::Message::Act(health_view::Action::SnapshotCollection))),
            },
        ];

        let global_list = vec![
            Command {
                category: t!("Global"),
                name: t!("Toggle Bottom Drawer"),
                keys: "Ctrl J",
                run: Box::new(Message::ToggleDrawer(None)),
            },
            Command {
                category: t!("Global"),
                name: t!("Settings"),
                keys: "Ctrl ,",
                run: Box::new(Message::OpenSettings),
            },
            Command {
                category: t!("Global"),
                name: t!("Notifications"),
                keys: "",
                run: Box::new(Message::ToggleHistory),
            },
            Command {
                category: t!("Global"),
                name: t!("Copy Diagnostics"),
                keys: "",
                run: Box::new(Message::CopyDiagnostics),
            },
        ];

        let mut all = Vec::new();
        match self.mode {
            Mode::Mods => {
                all.extend(mods_list);
                all.extend(conflicts_list);
                all.extend(health_list);
            }
            Mode::Conflicts => {
                all.extend(conflicts_list);
                all.extend(mods_list);
                all.extend(health_list);
            }
            Mode::Health => {
                all.extend(health_list);
                all.extend(mods_list);
                all.extend(conflicts_list);
            }
        }
        all.extend(global_list);
        all
    }

    fn filtered_commands(&self, query: &str) -> Vec<Command> {
        let q = query.trim().to_lowercase();
        let mut matches: Vec<Command> = self
            .command_list()
            .into_iter()
            .filter(|cmd| q.is_empty() || cmd.name.to_lowercase().contains(&q) || cmd.category.to_lowercase().contains(&q))
            .collect();
        // When typing a query, also surface matching installed mods as quick-jump targets.
        if !q.is_empty() {
            let mut mod_hits = 0usize;
            for i in 0..self.library.state.mods.len() {
                let label = self.library.display_name(i);
                if label.to_lowercase().contains(&q) {
                    matches.push(Command {
                        category: t!("Mod"),
                        name: label.to_owned(),
                        keys: "",
                        run: Box::new(Message::JumpToMod(i)),
                    });
                    mod_hits += 1;
                    if mod_hits >= 15 {
                        break;
                    }
                }
            }
        }
        matches
    }

    fn health_summary(&self) -> health_view::Summary<'_> {
        let (update_versions, behind_count) = match self.conflicts.behind_summary(&self.library) {
            Some((versions, count)) => (versions, Some(count)),
            None => (None, None),
        };
        let patch_pos = self
            .library
            .state
            .enabled
            .iter()
            .position(|&i| drukhal_core::merge::patch::is_patch(&self.library.state.mods[i].id));
        let pinned_last = patch_pos.is_some_and(|at| at + 1 == self.library.state.enabled.len());
        let patch_exists = self.library.patch.as_ref().is_some_and(|p| p.target().root(&self.library.user_dir).is_dir());
        health_view::Summary {
            game_version: self.library.game_version(),
            update_versions,
            enabled_count: self.library.state.enabled.len(),
            outdated_count: self.mods.outdated_count(&self.library),
            workshop_updates_count: self.updates.workshop_update_count(),
            stale_merges_count: self.library.stale.len(),
            behind_count,
            script_issues_count: self.conflicts.script_issue_count(&self.library),
            impact_findings_count: self.conflicts.impact_findings_count(&self.library),
            has_scan: self.conflicts.has_scan(),
            active_collection: &self.library.collections.active,
            pinned_last,
            patch_exists,
            vanilla_fios: self
                .conflicts
                .vanilla_fios()
                .iter()
                .filter(|item| !self.library.merged(&item.category, &item.key))
                .collect(),
        }
    }

    fn commands<'a>(&'a self, palette: &'a CommandPalette) -> Element<'a, Message> {
        let p = &self.palette;
        let matches = self.filtered_commands(&palette.query);
        let selected = palette.selected.min(matches.len().saturating_sub(1));
        let chosen = matches.get(selected).cloned();
        let list = column(matches.into_iter().enumerate().map(|(n, cmd)| {
            let active = n == selected;
            let cat = container(text(cmd.category.clone()).size(11).color(c(p.muted)))
                .padding([2, 6])
                .style(move |_| surface(p.container, p.muted, 6.0));
            button(
                row![
                    cat,
                    text(cmd.name.clone()).size(13),
                    space().width(Fill),
                    text(cmd.keys).size(12).font(MONO).color(c(p.muted))
                ]
                .spacing(8)
                .align_y(iced::Center),
            )
            .padding([8, 12])
            .width(Fill)
            .on_press(Message::RunCommand(cmd))
            .style(move |_, s| pill(if active { p.secondary } else { p.container_high }, p.on_window, s))
            .into()
        }))
        .spacing(2);
        let mut input = text_input(&t!("Type a command or mod name…"), &palette.query)
            .id(COMMAND_INPUT)
            .on_input(Message::Command)
            .padding([10, 14])
            .size(14)
            .style(move |_, _| style::field(p, RADIUS_SM, true));
        if let Some(cmd) = chosen {
            input = input.on_submit(Message::RunCommand(cmd));
        }
        let footer = text(t!("↑/↓ navigate · Enter run · Esc close")).size(11).color(c(p.muted));
        let card = container(column![input, iced::widget::scrollable(list).height(iced::Length::Shrink), footer].spacing(8))
            .padding(14)
            .width(600)
            .max_height(520)
            .style(move |_| container::Style {
                border: iced::Border {
                    radius: RADIUS_LG.into(),
                    width: 1.0,
                    color: hairline(p),
                },
                shadow: Shadow {
                    color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                    offset: Vector::new(0.0, 12.0),
                    blur_radius: 40.0,
                },
                ..surface(p.container_high, p.on_window, RADIUS_LG)
            });
        // A scrim; clicking it closes the palette.
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
            ..Default::default()
        }))
        .on_press(Message::CloseCommands);
        stack![
            scrim,
            container(opaque(card))
                .width(Fill)
                .padding(iced::Padding {
                    top: 96.0,
                    ..iced::Padding::ZERO
                })
                .center_x(Fill)
        ]
        .into()
    }
}

/// Where the colours came from, shortly.
pub fn source_name(source: &palette::Source) -> String {
    match source {
        palette::Source::GtkCss(_) => "matugen · gtk.css".to_owned(),
        palette::Source::Omarchy(path) => {
            let theme = path
                .parent()
                .and_then(|d| d.file_name())
                .map(|n| n.to_string_lossy().replace('-', " "))
                .unwrap_or_default();
            format!("Omarchy · {theme}")
        }
        palette::Source::Builtin => t!("Built-in Material"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_from_the_rail_or_the_collections_page_names_its_collection() {
        let from_rail = mods_view::Message::SwitchCollection("Ironman".to_owned());
        let from_page = mods_view::Message::Collections(collections_view::Message::Switch("Ironman".to_owned()));

        assert_eq!(switch_target(&from_rail), Some("Ironman"));
        assert_eq!(switch_target(&from_page), Some("Ironman"));
    }

    #[test]
    fn cancel_keeps_everything_without_saving() {
        let result = proceeds(Choice::Cancel, || panic!("cancel must not save"));

        assert_eq!(result, Ok(false));
    }

    #[test]
    fn discard_goes_ahead_without_saving() {
        let result = proceeds(Choice::Discard, || panic!("discard must not save"));

        assert_eq!(result, Ok(true));
    }

    #[test]
    fn save_goes_ahead_once_saved() {
        assert_eq!(proceeds(Choice::Save, || Ok("saved".to_owned())), Ok(true));
    }

    #[test]
    fn a_failed_save_stops_everything_with_its_error() {
        assert_eq!(proceeds(Choice::Save, || Err("disk full".to_owned())), Err("disk full".to_owned()));
    }

    #[test]
    fn a_patch_move_holds_up_switching_saving_and_backups_but_not_browsing() {
        let switch = Message::Mods(mods_view::Message::SwitchCollection("Ironman".to_owned()));
        let rename = Message::Mods(mods_view::Message::Collections(collections_view::Message::Rename));
        let restore = Message::Mods(mods_view::Message::Housekeeping(housekeeping_view::Message::Restore(0)));
        let save_merge = Message::Conflicts(conflicts_view::Message::SaveMerge);
        let second_move = Message::Mods(mods_view::Message::Collections(collections_view::Message::MovePatch));
        let browse = Message::Mods(mods_view::Message::View(mods_view::View::Collections));

        assert!(touches_patch(&switch) && touches_patch(&rename) && touches_patch(&restore) && touches_patch(&save_merge) && touches_patch(&second_move));
        assert!(!touches_patch(&browse));
    }

    #[test]
    fn setting_mods_aside_after_a_game_update_waits_for_a_patch_move_but_looking_does_not() {
        let disable = Message::GameUpdate(game_update_view::Message::Disable);
        let look = Message::GameUpdate(game_update_view::Message::Open { after_update: false });

        assert!(touches_patch(&disable));
        assert!(!touches_patch(&look));
    }

    #[test]
    fn the_topmost_layer_is_the_one_drawn_last() {
        assert_eq!(Open::default().top(), Layer::Page);
        assert_eq!(
            Open {
                history: true,
                game_update: true,
                steam_access: true,
                ..Open::default()
            }
            .top(),
            Layer::History
        );
        assert_eq!(
            Open {
                game_update: true,
                file_merge: true,
                merge_all: true,
                fix: true,
                ..Open::default()
            }
            .top(),
            Layer::GameUpdate
        );
        assert_eq!(
            Open {
                file_merge: true,
                merge_all: true,
                fix: true,
                ..Open::default()
            }
            .top(),
            Layer::FileMerge
        );
        assert_eq!(
            Open {
                fix: true,
                crash: true,
                settings: true,
                patches: true,
                ..Open::default()
            }
            .top(),
            Layer::Fix
        );
        assert_eq!(
            Open {
                crash: true,
                settings: true,
                patches: true,
                ..Open::default()
            }
            .top(),
            Layer::Crash
        );
        assert_eq!(
            Open {
                settings: true,
                patches: true,
                ..Open::default()
            }
            .top(),
            Layer::Settings
        );
        assert_eq!(
            Open {
                pending: true,
                command: true,
                history: true,
                ..Open::default()
            }
            .top(),
            Layer::Pending
        );
    }

    #[test]
    fn other_messages_switch_nothing() {
        assert_eq!(switch_target(&mods_view::Message::Save), None);
    }
}
