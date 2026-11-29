//! Preferences: the game and where it lives, the AI that merges, how the
//! load order is shown, backups, Steam, the desktop colours and updates.
//! Everything this sheet changes comes from `drukhal-core`'s settings.

use std::collections::BTreeSet;
use std::path::PathBuf;

use drukhal_core::merge::ai::{self, Provider};
use drukhal_core::merge::{collection, conflicts, external};
use drukhal_core::settings::{self, DisabledOrder, GameOptions, Settings, UpdateOptions};
use drukhal_core::update::{self, Release};
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, text_editor, text_input};
use iced::{Background, Color, Element, Fill, Shadow, Task, Vector};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, c, field, ghost, icon, icons, pill, surface};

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
}

impl Tab {
    const ALL: [Tab; 8] = [Tab::Game, Tab::Mods, Tab::Merging, Tab::Ai, Tab::Steam, Tab::Appearance, Tab::Backups, Tab::Updates];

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

/// The settings being edited, as text until saved.
pub struct Draft {
    tab: Tab,
    kind: Kind,
    api_key: String,
    /// Whether a key is already saved in the keyring for the provider.
    key_saved: bool,
    model: String,
    base_url: String,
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
    Model(String),
    BaseUrl(String),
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
    Checked(Result<Release, String>),
    ClearAiCache,
    Cleared(String),
    OpenBackups,
    OpenReleases,
    OpenRelease(String),
    OpenSteamKeyPage,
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
        let (kind, api_key, model, base_url) = match &s.provider {
            Provider::Anthropic { api_key, model } => (Kind::Claude, api_key.clone(), model.clone(), String::new()),
            Provider::OpenAiCompatible { base_url, model, api_key } if base_url.contains("openrouter.ai") => (Kind::OpenRouter, api_key.clone(), model.clone(), base_url.clone()),
            Provider::OpenAiCompatible { base_url, model, api_key } => (Kind::Other, api_key.clone(), model.clone(), base_url.clone()),
        };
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
            api_key,
            key_saved: s.key_in_keyring,
            model,
            base_url,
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
            parallel: s.parallel_merges.unwrap_or_else(|| settings::default_parallel(&s.provider)).clamp(1, settings::MAX_PARALLEL),
            instructions: text_editor::Content::with_text(&s.ai_instructions),
            merge_tool: if s.merge_tool.is_empty() { external::detect().unwrap_or_default().to_owned() } else { s.merge_tool.clone() },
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
            checking: false,
            checked: None,
            notice: None,
        }
    }

    /// Reads the Steam key from the system keyring when the sheet opens, so
    /// a key saved there isn't shown as an empty field. Blocks on a possible
    /// unlock prompt, so it runs off the UI thread; a keyring that isn't
    /// available simply leaves the field as it was.
    pub fn load_steam_key(&self) -> Task<Message> {
        Task::perform(
            async { tokio::task::spawn_blocking(|| drukhal_core::secrets::get(drukhal_core::secrets::STEAM)).await.unwrap_or_else(|_| Err(t!("The keyring call failed"))) },
            |found| Message::SteamKeyLoaded(found.ok().flatten().filter(|key| !key.is_empty())),
        )
    }

    /// Applies a message; `Some` when the sheet should close, with what was
    /// saved (`None` inside for Cancel). The task is for work that takes a
    /// moment, such as asking GitHub for the latest release.
    pub fn update(&mut self, current: &Settings, message: Message) -> (Option<Result<Option<Saved>, String>>, Task<Message>) {
        let mut task = Task::none();
        match message {
            Message::Tab(tab) => self.tab = tab,
            Message::Kind(kind) => {
                if kind != self.kind {
                    self.kind = kind;
                    self.api_key.clear();
                    self.key_saved = false;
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
                }
            }
            Message::ApiKey(key) => self.api_key = key,
            Message::Model(model) => self.model = model,
            Message::BaseUrl(url) => self.base_url = url,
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
                if !self.steam_touched && let Some(key) = key {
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
                task = Task::perform(async move { tokio::task::spawn_blocking(move || update::latest(prereleases)).await.unwrap_or_else(|_| Err(t!("The check failed"))) }, Message::Checked);
            }
            Message::Checked(result) => {
                self.checking = false;
                self.checked = Some(result);
            }
            Message::ClearAiCache => task = Task::perform(async { tokio::task::spawn_blocking(|| drukhal_core::merge::ai_cache::clear().map_err(|e| e.to_string())).await.unwrap_or_else(|_| Err(t!("The cache couldn't be cleared"))) }, |result| Message::Cleared(match result {
                Ok(()) => t!("Cache cleared"),
                Err(error) => tf!("Could not clear the AI cache: {error}", error = error),
            })),
            Message::Cleared(notice) => self.notice = Some((notice, false)),
            Message::OpenBackups => self.open(&self.backup_dir.display().to_string()),
            Message::OpenReleases => self.open(update::RELEASES_URL),
            Message::OpenRelease(url) => self.open(&url),
            Message::OpenSteamKeyPage => self.open("https://steamcommunity.com/dev/apikey"),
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
        let mut s = current.clone();
        let key = self.api_key.trim().to_owned();
        s.provider = match self.kind {
            Kind::Claude => Provider::Anthropic { api_key: String::new(), model: self.model.trim().to_owned() },
            Kind::OpenRouter | Kind::Other => Provider::OpenAiCompatible { base_url: self.base_url.trim().to_owned(), model: self.model.trim().to_owned(), api_key: String::new() },
        };
        let mut notice = t!("Settings saved");
        if !key.is_empty() {
            // The keyring keeps the key; without one, the settings file does.
            match drukhal_core::secrets::set(drukhal_core::secrets::kind(&s.provider), &key) {
                Ok(()) => s.key_in_keyring = true,
                Err(e) => {
                    *settings::api_key_mut(&mut s.provider) = key;
                    s.key_in_keyring = false;
                    notice = tf!("Settings saved. The keyring couldn't be reached ({error}), so the key is in the settings file, readable only by you.", error = e);
                }
            }
        } else if !self.key_saved {
            s.key_in_keyring = false;
        }
        // The Steam key is changed only when something was typed.
        let steam = self.steam_key.trim().to_owned();
        if !steam.is_empty() && steam != current.steam_key {
            match drukhal_core::secrets::set(drukhal_core::secrets::STEAM, &steam) {
                Ok(()) => s.steam_key.clear(),
                Err(e) => {
                    s.steam_key = steam;
                    notice = tf!("Settings saved. The keyring couldn't be reached ({error}), so the Steam key is in the settings file, readable only by you.", error = e);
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
        s.updates = UpdateOptions { check_at_startup: self.check_at_startup, skipped_version: self.skipped_version.clone(), prereleases: self.prereleases };
        let path = |t: &str| (!t.trim().is_empty()).then(|| PathBuf::from(t.trim()));
        let merged = self.merged_name.trim();
        s.game = GameOptions {
            executable: path(&self.executable),
            data_dir: path(&self.data_dir),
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
            extra_mod_dir: path(&self.extra_mod_dir),
            merge_to_extra: self.merge_to_extra,
        };
        s.save(&settings::path()).map_err(|e| tf!("Could not save settings: {error}", error = e))?;
        let reload = s.game.data_dir != current.game.data_dir || s.game.executable != current.game.executable || s.game.extra_mod_dir != current.game.extra_mod_dir;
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
        };
        let rail = column(Tab::ALL.into_iter().map(|tab| {
            let on = tab == self.tab;
            let fg = if on { p.on_window } else { p.muted };
            button(row![icon(tab.icon(), 18, fg), text(tab.label()).size(13).color(c(fg))].spacing(10).align_y(iced::Center))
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
                    button(text(t!("Cancel")).size(14)).padding([10, 18]).on_press(Message::Close).style(move |_, s| ghost(p.on_window, s)),
                    button(text(t!("Save")).size(14).color(c(p.on_accent))).padding([10, 18]).on_press(Message::Save).style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8),
            ]
            .spacing(12),
        )
        .padding(22)
        .width(880)
        .max_height(760)
        .style(move |_| container::Style { shadow: Shadow { color: Color::from_rgba(0.0, 0.0, 0.0, 0.45), offset: Vector::new(0.0, 12.0), blur_radius: 40.0 }, ..surface(p.container_high, p.on_window, 24.0) });
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style { background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))), ..Default::default() })).on_press(Message::Close);
        stack![scrim, container(opaque(card)).center(Fill)].into()
    }

    fn group<'a>(&'a self, p: &'a Palette, title: String, rows: Vec<Element<'a, Message>>) -> Element<'a, Message> {
        container(
            column(std::iter::once(text(title).size(15).color(c(p.accent)).into()).chain(rows)).spacing(8),
        )
        .padding(14)
        .width(Fill)
        .style(move |_| surface(p.container, p.on_window, 16.0))
        .into()
    }

    fn label<'a>(&'a self, p: &'a Palette, hint: String) -> Element<'a, Message> {
        text(hint).size(12).color(c(p.muted)).into()
    }

    fn input<'a>(&'a self, p: &'a Palette, placeholder: String, value: &'a str, on: fn(String) -> Message) -> Element<'a, Message> {
        text_input(&placeholder, value).on_input(on).padding([8, 12]).width(Fill).style(move |_, _| field(p, 10.0, false)).into()
    }

    fn toggle<'a>(&'a self, _p: &'a Palette, label: String, on: bool, on_toggle: fn(bool) -> Message) -> Element<'a, Message> {
        row![text(label).size(13).width(Fill), iced::widget::toggler(on).on_toggle(on_toggle).size(18)].spacing(12).align_y(iced::Center).into()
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
                self.toggle(p, t!("Refresh descriptors before playing"), self.refresh_descriptors, Message::RefreshDescriptors),
                self.toggle(p, t!("Close after launching the game"), self.close_after_launch, Message::CloseAfterLaunch),
            ],
        );
        let note = if drukhal_core::platform::is_flatpak() { t!("In the Flatpak, Steam starts the game, so set launch options in Steam: right-click Stellaris, choose Properties, then Launch Options.") } else { String::new() };
        let mut page = column![folders, launching].spacing(12);
        if !note.is_empty() {
            page = page.push(text(note).size(12).color(c(p.warning)));
        }
        page.into()
    }

    fn mods_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let segment = |label: String, order: DisabledOrder| {
            let on = self.disabled_order == order;
            button(text(label).size(13)).padding([6, 12]).on_press(Message::DisabledOrder(order)).style(move |_, s| if on { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
        };
        let list = self.group(
            p,
            t!("The load order"),
            vec![
                self.toggle(p, t!("Hide category headers"), self.hide_category_headers, Message::HideCategoryHeaders),
                self.toggle(p, t!("Show conflicts between a mod and the mods it depends on"), self.show_dependency_conflicts, Message::ShowDependencyConflicts),
                self.label(p, t!("Smart Sort sections and where you placed mods are set in Sort Load Order.")),
            ],
        );
        let disabled = self.group(
            p,
            t!("The disabled list"),
            vec![
                self.label(p, t!("How the mods you turned off are ordered")),
                row![segment(t!("By name"), DisabledOrder::Name), segment(t!("Recently updated"), DisabledOrder::RecentlyUpdated)].spacing(4).into(),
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
            let subtitle = if self.game_language == id { tf!("{name} · the game's language", name = name) } else { name.to_owned() };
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
                self.label(p, t!("Localisation in languages you don't play in adds conflicts you don't need to solve. Changes apply on the next scan.")),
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
                if name_ok { space().height(0).into() } else { text(t!("Needs {Name}, or every collection's merge gets the same name")).size(12).color(c(p.error)).into() },
            ],
        );
        let mut presets = row![].spacing(6);
        for (i, (name, _)) in external::PRESETS.iter().enumerate() {
            presets = presets.push(button(text(*name).size(12)).padding([6, 10]).on_press(Message::MergeToolPreset(i)).style(move |_, s| pill(p.container_high, p.on_window, s)));
        }
        let tool = self.group(
            p,
            t!("External merge tool"),
            vec![
                self.label(p, t!("Merge Tool…, on the Conflicts page and when merging a file, opens two versions in this program, and uses what you save. {left}, {right}, {base} and {output} stand for the files.")),
                text_input("meld {left} {right}", &self.merge_tool).on_input(Message::MergeTool).padding([8, 12]).width(Fill).font(MONO).style(move |_, _| field(p, 10.0, false)).into(),
                presets.into(),
            ],
        );
        column![scan, merged, tool].spacing(12).into()
    }

    fn ai_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let segment = |label: String, kind: Kind| {
            let on = self.kind == kind;
            button(text(label).size(13)).padding([6, 12]).on_press(Message::Kind(kind)).style(move |_, s| if on { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
        };
        let key_hint = if self.key_saved && self.api_key.is_empty() { t!("A key is saved in the keyring; type a new one to replace it") } else { t!("API key") };
        let mut fields = vec![
            row![segment(t!("Claude"), Kind::Claude), segment(t!("OpenRouter"), Kind::OpenRouter), segment(t!("Other"), Kind::Other)].spacing(4).into(),
            self.label(p, t!("API key")),
            text_input(&key_hint, &self.api_key).on_input(Message::ApiKey).secure(true).padding([8, 12]).width(Fill).style(move |_, _| field(p, 10.0, false)).into(),
        ];
        match self.kind {
            Kind::Claude => {
                fields.push(self.label(p, t!("Model")));
                let models = row(ai::builtin_claude_models().into_iter().map(|m| {
                    let on = m.id == self.model;
                    button(text(m.name).size(12)).padding([5, 10]).on_press(Message::Model(m.id)).style(move |_, s| if on { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) }).into()
                }))
                .spacing(4)
                .wrap();
                fields.push(models.into());
                fields.push(self.label(p, t!("Leave the key empty to use the ANTHROPIC_API_KEY environment variable.")));
            }
            Kind::OpenRouter => {
                fields.push(self.label(p, t!("Model, as OpenRouter names it")));
                fields.push(self.input(p, "anthropic/claude-sonnet-5.5".to_owned(), &self.model, Message::Model));
            }
            Kind::Other => {
                fields.push(self.label(p, t!("Server, the part before /chat/completions")));
                fields.push(self.input(p, "http://localhost:11434/v1".to_owned(), &self.base_url, Message::BaseUrl));
                fields.push(self.label(p, t!("Model")));
                fields.push(self.input(p, "qwen3".to_owned(), &self.model, Message::Model));
                fields.push(self.label(p, t!("OpenRouter, or a local server such as Ollama (http://localhost:11434/v1) or LM Studio (http://localhost:1234/v1). Use a model that's good at code; small local models often produce broken merges.")));
            }
        }
        let choice = self.group(p, t!("AI merging"), fields);
        let parallel = self.group(
            p,
            t!("Merge All"),
            vec![
                self.label(p, tf!("Merges at once: {count} (1 to {max})", count = self.parallel, max = settings::MAX_PARALLEL)),
                row![
                    iced::widget::slider(1..=settings::MAX_PARALLEL, self.parallel, Message::Parallel).width(Fill).step(1_u32),
                    text(self.parallel.to_string()).font(MONO).size(13).color(c(p.muted)).width(24),
                ]
                .spacing(10)
                .align_y(iced::Center)
                .into(),
                self.label(p, t!("How many objects Merge All sends to the provider at the same time. Lower it if the provider rate-limits you.")),
            ],
        );
        let instructions = self.group(
            p,
            t!("Model instructions"),
            vec![
                self.label(p, t!("Sent with every AI request. The default asks the model to work from the text it was given and keep its reasoning short.")),
                container(text_editor(&self.instructions).on_action(Message::Instructions).padding(8).height(150)).width(Fill).style(move |_| surface(p.container_low, p.on_window, 10.0)).into(),
                row![
                    button(text(t!("Reset to default")).size(12)).padding([6, 12]).on_press(Message::ResetInstructions).style(move |_, s| pill(p.container_high, p.on_window, s)),
                    space().width(Fill),
                    button(text(t!("Clear AI cache")).size(12)).padding([6, 12]).on_press(Message::ClearAiCache).style(move |_, s| ghost(p.muted, s)),
                ]
                .spacing(6)
                .into(),
            ],
        );
        column![choice, parallel, instructions].spacing(12).into()
    }

    fn steam_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let hint = if self.steam_saved { t!("Type a new key to replace the saved one; leave it empty to keep it.") } else { t!("With your own Steam Web API key, the mod list also checks the Workshop's “Required items” of enabled mods, and suggested compatibility patches can be found on the Workshop. Get a key at steamcommunity.com/dev/apikey.") };
        self.group(
            p,
            t!("Steam Workshop"),
            vec![
                self.label(p, hint),
                self.label(p, t!("Steam Web API key")),
                {
                    let placeholder = t!("Steam Web API key");
                    text_input(&placeholder, &self.steam_key).on_input(Message::SteamKey).secure(true).padding([8, 12]).width(Fill).style(move |_, _| field(p, 10.0, false)).into()
                },
                button(text(t!("Open the Steam Web API key page")).size(12)).padding([6, 12]).on_press(Message::OpenSteamKeyPage).style(move |_, s| pill(p.container_high, p.on_window, s)).into(),
            ],
        )
    }

    fn backups_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        self.group(
            p,
            t!("Backups"),
            vec![
                self.label(p, t!("The load order and the merged patch are backed up before DrukhalManager changes them. The copies are kept here:")),
                container(text(self.backup_dir.display().to_string()).font(MONO).size(12)).padding([8, 12]).width(Fill).style(move |_| surface(p.container_low, p.on_window, 8.0)).into(),
                button(text(t!("Open the backups folder")).size(12)).padding([6, 12]).on_press(Message::OpenBackups).style(move |_, s| pill(p.container_high, p.on_window, s)).into(),
            ],
        )
    }

    fn updates_page<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let flatpak = drukhal_core::platform::is_flatpak();
        let version = tf!("Version {version}{flatpak}", version = update::CURRENT, flatpak = if flatpak { t!(" (Flatpak)") } else { String::new() });
        let mut rows = vec![
            text(version).size(13).into(),
            text(t!("DrukhalManager")).size(18).into(),
            self.toggle(p, t!("Check for updates at startup"), self.check_at_startup, Message::CheckAtStartup),
            self.toggle(p, t!("Include test versions, which may have bugs"), self.prereleases, Message::Prereleases),
            row![
                text(if self.checking { t!("Asking GitHub…") } else { t!("Check for updates") }).size(13).color(c(p.muted)).width(Fill),
                button(text(t!("Check")).size(12)).padding([6, 12]).on_press_maybe((!self.checking).then_some(Message::CheckUpdates)).style(move |_, s| pill(p.secondary, p.on_window, s)),
            ]
            .spacing(8)
            .align_y(iced::Center)
            .into(),
        ];
        if let Some(result) = &self.checked {
            match result {
                Ok(release) if update::is_newer(&release.version, update::CURRENT) => {
                    let title = if release.prerelease { tf!("Test version {version} is available", version = &release.version) } else { tf!("Version {version} is available", version = &release.version) };
                    rows.push(text(title).size(13).color(c(p.success)).into());
                    if !release.notes.is_empty() {
                        rows.push(container(scrollable(text(release.notes.replace("**", "")).size(12)).height(140)).padding(10).width(Fill).style(move |_| surface(p.container_low, p.on_window, 10.0)).into());
                    }
                    rows.push(
                        row![
                            button(text(t!("Open release page")).size(12)).padding([6, 12]).on_press(Message::OpenRelease(release.url.clone())).style(move |_, s| pill(p.container_high, p.on_window, s)),
                            button(text(t!("Ignore this version")).size(12)).padding([6, 12]).on_press(Message::IgnoreVersion(release.version.clone())).style(move |_, s| ghost(p.muted, s)),
                        ]
                        .spacing(6)
                        .into(),
                    );
                    if flatpak && !release.prerelease {
                        rows.push(text(t!("Flatpak installs new versions of DrukhalManager with “flatpak update”.")).size(12).color(c(p.muted)).into());
                    }
                }
                Ok(_) => rows.push(text(t!("DrukhalManager is up to date")).size(13).color(c(p.success)).into()),
                Err(e) => rows.push(text(e.as_str()).size(12).color(c(p.error)).into()),
            }
        }
        rows.push(button(text(t!("Open the releases on GitHub")).size(12)).padding([6, 12]).on_press(Message::OpenReleases).style(move |_, s| pill(p.container_high, p.on_window, s)).into());
        self.group(p, t!("Updates"), rows)
    }
}

fn appearance_page<'a>(p: &'a Palette) -> Element<'a, Message> {
    let swatch = |color: crate::palette::Rgb| container(space()).width(28).height(28).style(move |_| surface(color, color, 999.0)).into();
    container(
        column![
            text(t!("Colours")).size(15).color(c(p.accent)),
            text(tf!("DrukhalManager follows the desktop's colours: {source}.", source = crate::source_name(&p.source))).size(13),
            row([p.accent, p.secondary, p.container_high, p.success, p.warning, p.error].map(swatch)).spacing(6),
            text(t!("A theme switch shows here at once; there's nothing to set.")).size(12).color(c(p.muted)),
        ]
        .spacing(8),
    )
    .padding(14)
    .width(Fill)
    .style(move |_| surface(p.container, p.on_window, 16.0))
    .into()
}
