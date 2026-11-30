//! The Updates page: whether a newer DrukhalManager has been released, which
//! enabled Workshop mods Steam changed since the game was last launched from
//! here, and which have a newer version the Workshop has but Steam hasn't
//! downloaded yet.

use std::collections::HashMap;
use std::time::Instant;

use drukhal_core::mods::{last_session, saves};
use drukhal_core::paradox::workshop;
use drukhal_core::update::{self, Release};
use iced::widget::{button, column, container, row, scrollable, space, text, toggler};
use iced::{Element, Fill, Length, Task};

use crate::library::Library;
use crate::logs_view::age;
use crate::palette::Palette;
use crate::style::{MONO, c, filled_chip, ghost, icon, icons, pill, surface};

/// How often the Workshop is asked about waiting updates, as in GTK.
const CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(30 * 60);

pub struct State {
    release: Option<Result<Release, String>>,
    checking: bool,
    /// When the Workshop last answered, and what it said.
    published: Option<Result<HashMap<u64, u64>, String>>,
    checking_workshop: bool,
    /// Enabled mods Steam updated since the last launch: index, when.
    since_last: Vec<(usize, u64)>,
    last_at: Option<u64>,
    /// Enabled mods with a newer version on the Workshop than Steam has.
    waiting: Vec<(usize, u64)>,
    prereleases: bool,
    startup_check: bool,
    skipped: Option<String>,
    /// When the Workshop was last asked, for the half-hourly check, and when
    /// that was, in Unix seconds, for the page's "checked …" line.
    last_check: Option<Instant>,
    last_check_at: Option<u64>,
    /// Where installing the new release through Flatpak stands.
    install: Option<Progress>,
    /// A restart was already asked for; a second press changes nothing.
    restarting: bool,
}

/// How an update installed through the Flatpak portal is going.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Running(u32),
    /// Nothing to install; only the portal reports this, so only it builds it.
    #[cfg(unix)]
    NothingToDo,
    /// The install finished; only the portal reports this, so only it builds it.
    #[cfg(unix)]
    Done,
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum Message {
    /// Install the new release through the Flatpak portal. Must not run while
    /// a Merge All is active or the merged patch is moving.
    InstallUpdate,
    Installing(Progress),
    /// Start the updated version and quit.
    Restart,
    Restarted(Result<(), String>),
    CheckNow,
    Checked(Result<Release, String>),
    OpenRelease,
    Skip(String),
    TogglePrereleases(bool),
    ToggleStartupCheck(bool),
    CheckWorkshop,
    /// The timer's half-hourly check; its failures are logged, not announced.
    AutoCheck,
    WorkshopChecked(Result<HashMap<u64, u64>, String>),
    AutoChecked(Result<HashMap<u64, u64>, String>),
    Notes(u64),
    SteamDownloads,
    MarkSeen,
}

impl State {
    pub fn new(library: &Library) -> Self {
        let mut state = Self {
            release: None,
            checking: false,
            published: None,
            checking_workshop: false,
            since_last: Vec::new(),
            last_at: None,
            waiting: Vec::new(),
            prereleases: library.settings.updates.prereleases,
            startup_check: library.settings.updates.check_at_startup,
            skipped: library.settings.updates.skipped_version.clone(),
            last_check: None,
            last_check_at: None,
            install: None,
            restarting: false,
        };
        state.refresh(library);
        state
    }

    /// Whether the installed update is waiting for a restart. Only the
    /// Flatpak portal finishes an install, so anywhere else this is false.
    #[cfg(unix)]
    fn installed(&self) -> bool {
        self.install == Some(Progress::Done)
    }

    /// Whether the installed update is waiting for a restart. Only the
    /// Flatpak portal finishes an install, so anywhere else this is false.
    #[cfg(not(unix))]
    fn installed(&self) -> bool {
        false
    }

    /// The mods Steam changed, and the last launch, again.
    pub fn refresh(&mut self, library: &Library) {
        let times = library.workshop_times();
        self.since_last = updated_since(library, &times);
        self.last_at = library.last_session.as_ref().map(|s| s.at).filter(|at| *at > 0);
        self.recompute_waiting(library, &times);
    }

    fn recompute_waiting(&mut self, library: &Library, times: &HashMap<u64, u64>) {
        let Some(Ok(published)) = &self.published else {
            self.waiting = Vec::new();
            return;
        };
        let ids = library.enabled_workshop_ids();
        let published: HashMap<u64, u64> = published.iter().filter(|(id, _)| ids.contains(id)).map(|(id, t)| (*id, *t)).collect();
        self.waiting = last_session::waiting(times, &published).into_iter().filter_map(|(id, at)| Some((library.state.mods.iter().position(|m| m.descriptor.remote_file_id == Some(id))?, at))).collect();
    }

    /// Starts a Workshop check. The timer's check is rate-limited like GTK's
    /// and keeps quiet about failures; a click always asks and reports.
    fn begin_check(&mut self, library: &Library, quiet: bool) -> (Task<Message>, Option<(String, bool)>) {
        if self.checking_workshop {
            return (Task::none(), None);
        }
        if quiet && self.last_check.is_some_and(|at| at.elapsed() < CHECK_EVERY) {
            return (Task::none(), None);
        }
        let ids = library.enabled_workshop_ids();
        if ids.is_empty() {
            return (Task::none(), (!quiet).then(|| (t!("No Workshop mods are in the load order"), true)));
        }
        self.checking_workshop = true;
        let task = Task::perform(
            async move {
                match tokio::task::spawn_blocking(move || workshop::published_times(&ids)).await {
                    Ok(result) => result,
                    Err(_) => Err(t!("The check failed unexpectedly").to_owned()),
                }
            },
            move |result| if quiet { Message::AutoChecked(result) } else { Message::WorkshopChecked(result) },
        );
        (task, None)
    }

    /// A Workshop answer: keep what it knows, even when it's an old answer,
    /// and work out the waiting list again.
    fn apply_workshop(&mut self, library: &Library, result: Result<HashMap<u64, u64>, String>, quiet: bool) -> Option<(String, bool)> {
        self.checking_workshop = false;
        self.last_check = Some(Instant::now());
        self.last_check_at = Some(saves::now());
        match result {
            Ok(times) => {
                let mut published = match self.published.take() {
                    Some(Ok(known)) => known,
                    _ => HashMap::new(),
                };
                published.extend(times);
                self.published = Some(Ok(published));
                self.refresh(library);
                None
            }
            Err(e) => {
                if quiet {
                    drukhal_core::diagnostics::log!("updates", "Could not check the Workshop for updates: {e}");
                    None
                } else {
                    self.published = Some(Err(e.clone()));
                    Some((tf!("Could not check the Workshop: {error}", error = e), true))
                }
            }
        }
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Option<(String, bool)>) {
        let mut notice = None;
        let task = match message {
            Message::InstallUpdate => {
                if !drukhal_core::platform::is_flatpak() {
                    return self.update(library, Message::OpenRelease);
                }
                if matches!(self.install, Some(Progress::Running(_))) {
                    return (Task::none(), None);
                }
                self.install = Some(Progress::Running(0));
                Task::run(portal::install(), Message::Installing)
            }
            Message::Installing(progress) => {
                #[cfg(unix)]
                if progress == Progress::Done {
                    notice = Some((t!("DrukhalManager was updated. Restart to use the new version."), false));
                }
                self.install = Some(progress);
                Task::none()
            }
            Message::Restart => {
                if self.restarting {
                    return (Task::none(), None);
                }
                if library.state.dirty
                    && let Err(e) = library.save()
                {
                    return (Task::none(), Some((e, true)));
                }
                self.restarting = true;
                Task::perform(portal::relaunch(), Message::Restarted)
            }
            Message::Restarted(Ok(())) => iced::exit(),
            Message::Restarted(Err(e)) => {
                self.restarting = false;
                notice = Some((tf!("Could not restart: {error}. Close DrukhalManager and open it again.", error = e), true));
                Task::none()
            }
            Message::CheckNow => {
                if self.checking {
                    return (Task::none(), None);
                }
                self.checking = true;
                Task::perform(check_release(self.prereleases), Message::Checked)
            }
            Message::Checked(result) => {
                self.checking = false;
                if let Ok(release) = &result
                    && update::is_newer(&release.version, update::CURRENT)
                    && self.skipped.as_deref() != Some(release.version.as_str())
                {
                    notice = Some((if release.prerelease {
                        tf!("Test version {version} of DrukhalManager is available", version = &release.version)
                    } else {
                        tf!("DrukhalManager {version} is available", version = &release.version)
                    }, false));
                }
                self.release = Some(result);
                Task::none()
            }
            Message::OpenRelease => {
                let url = match &self.release {
                    Some(Ok(release)) if !release.url.is_empty() => release.url.clone(),
                    _ => update::RELEASES_URL.to_owned(),
                };
                notice = Some(match drukhal_core::platform::open(&url) {
                    Ok(()) => (String::new(), false),
                    Err(e) => (tf!("Could not open the releases page: {error}", error = e), true),
                });
                Task::none()
            }
            Message::Skip(version) => {
                self.skipped = Some(version.clone());
                library.settings.updates.skipped_version = Some(version);
                notice = Some(match library.save_settings() {
                    Ok(()) => (t!("This version won't be announced again"), false),
                    Err(e) => (e, true),
                });
                Task::none()
            }
            Message::TogglePrereleases(on) => {
                self.prereleases = on;
                library.settings.updates.prereleases = on;
                if let Err(e) = library.save_settings() {
                    notice = Some((e, true));
                }
                Task::none()
            }
            Message::ToggleStartupCheck(on) => {
                self.startup_check = on;
                library.settings.updates.check_at_startup = on;
                if let Err(e) = library.save_settings() {
                    notice = Some((e, true));
                }
                Task::none()
            }
            Message::CheckWorkshop | Message::AutoCheck => {
                let (task, found) = self.begin_check(library, matches!(&message, Message::AutoCheck));
                notice = found;
                task
            }
            Message::WorkshopChecked(result) => {
                notice = self.apply_workshop(library, result, false);
                Task::none()
            }
            Message::AutoChecked(result) => {
                notice = self.apply_workshop(library, result, true);
                Task::none()
            }
            Message::Notes(id) => {
                notice = Some(match drukhal_core::platform::open(&last_session::change_notes_url(id)) {
                    Ok(()) => (String::new(), false),
                    Err(e) => (tf!("Could not open the change notes: {error}", error = e), true),
                });
                Task::none()
            }
            Message::SteamDownloads => {
                notice = Some(match drukhal_core::platform::open("steam://open/downloads") {
                    Ok(()) => (String::new(), false),
                    Err(e) => (tf!("Could not open Steam: {error}", error = e), true),
                });
                Task::none()
            }
            Message::MarkSeen => {
                let times = library.workshop_times();
                let ids: Vec<u64> = self.since_last.iter().filter_map(|&(i, _)| library.state.mods.get(i).and_then(|m| m.descriptor.remote_file_id)).collect();
                let saved = library.last_session.as_mut().map(|last| {
                    last.mark_seen(&ids, &times);
                    last.save(&last_session::path())
                });
                self.refresh(library);
                match saved {
                    Some(Err(e)) => notice = Some((tf!("Could not remember the seen updates: {error}", error = e), true)),
                    _ => notice = Some((t!("Marked as seen"), false)),
                }
                Task::none()
            }
        };
        (task, notice.filter(|(message, _)| !message.is_empty()))
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let head = row![
            text(t!("Updates")).size(20),
            space().width(Fill),
            text(tf!("DrukhalManager {version}", version = update::CURRENT)).size(12).color(c(p.muted)),
            button(row![icon(icons::REFRESH, 16, p.on_window), text(if self.checking { t!("Checking…") } else { t!("Check now") }).size(13)].spacing(6).align_y(iced::Center))
                .padding([8, 14])
                .on_press(Message::CheckNow)
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        let release: Element<'a, Message> = match &self.release {
            Some(Ok(release)) if update::is_newer(&release.version, update::CURRENT) => {
                if self.skipped.as_deref() == Some(release.version.as_str()) {
                    container(text(tf!("DrukhalManager {version} is available; you chose not to be told again.", version = &release.version)).size(13).color(c(p.muted))).padding(16).width(Fill).style(move |_| surface(p.container, p.on_window, 28.0)).into()
                } else {
                    let notes = if release.notes.trim().is_empty() { t!("No release notes.") } else { release.notes.clone() };
                    let installable = drukhal_core::platform::is_flatpak() && !release.prerelease;
                    let mut actions = row![].spacing(8);
                    if self.installed() {
                        actions = actions.push(button(text(t!("Restart")).size(14).color(c(p.on_accent))).padding([9, 18]).on_press(Message::Restart).style(move |_, s| pill(p.accent, p.on_accent, s)));
                    } else if installable {
                        let running = matches!(self.install, Some(Progress::Running(_)));
                        actions = actions.push(button(text(t!("Update")).size(14).color(c(p.on_accent))).padding([9, 18]).on_press_maybe((!running).then_some(Message::InstallUpdate)).style(move |_, s| pill(p.accent, p.on_accent, s)));
                    }
                    actions = actions.push(
                        button(text(t!("Open release page")).size(14).color(c(if installable { p.on_window } else { p.on_accent })))
                            .padding([9, 18])
                            .on_press(Message::OpenRelease)
                            .style(move |_, s| if installable { pill(p.container_high, p.on_window, s) } else { pill(p.accent, p.on_accent, s) }),
                    );
                    actions = actions.push(button(text(t!("Skip this version")).size(14)).padding([9, 18]).on_press(Message::Skip(release.version.clone())).style(move |_, s| pill(p.container_high, p.on_window, s)));
                    let status: Element<'a, Message> = self.install.as_ref().map_or_else(|| space().into(), |progress| {
                        let (line, color) = match progress {
                            Progress::Running(percent) => (tf!("Updating DrukhalManager… {percent}%", percent = percent), p.muted),
                            #[cfg(unix)]
                            Progress::Done => (t!("DrukhalManager was updated. Restart to use the new version."), p.success),
                            #[cfg(unix)]
                            Progress::NothingToDo => (t!("No update to install yet. A new release can take a few minutes to reach Flatpak."), p.muted),
                            Progress::Failed(message) => (failure(message), p.error),
                        };
                        text(line).size(12).color(c(color)).into()
                    });
                    container(
                        column![
                            row![text(if release.prerelease { tf!("Test version {version}", version = &release.version) } else { tf!("Version {version} is available", version = &release.version) }).size(17), if release.prerelease { filled_chip(t!("Test version"), p.warning, p.window) } else { filled_chip(t!("New"), p.accent, p.on_accent) }].spacing(8).align_y(iced::Center),
                            container(scrollable(text(notes).size(12).font(MONO)).height(Length::Shrink)).max_height(180),
                            actions,
                            status,
                        ]
                        .spacing(10),
                    )
                    .padding(16)
                    .width(Fill)
                    .style(move |_| surface(p.container, p.on_window, 28.0))
                    .into()
                }
            }
            Some(Ok(_)) => container(column![text(t!("DrukhalManager is up to date")).size(15), text(tf!("The latest release is {version}.", version = update::CURRENT)).size(12).color(c(p.muted))].spacing(4)).padding(16).width(Fill).style(move |_| surface(p.container, p.on_window, 28.0)).into(),
            Some(Err(e)) => container(text(tf!("Could not check for updates: {error}", error = e)).size(13).color(c(p.error))).padding(16).width(Fill).style(move |_| surface(p.container, p.on_window, 28.0)).into(),
            None => container(column![text(t!("Check for a new release")).size(15), text(if drukhal_core::platform::is_flatpak() { t!("In the Flatpak, updates are installed by the Flatpak update portal from the repository it came from. Open the release page to read what changed.") } else { t!("DrukhalManager can ask GitHub for its latest release. Nothing is downloaded: the release page opens in your browser.") }).size(12).color(c(p.muted))].spacing(4)).padding(16).width(Fill).style(move |_| surface(p.container, p.on_window, 28.0)).into(),
        };

        let mut workshop = column![].spacing(10);
        workshop = workshop.push(
            row![
                column![
                    text(t!("Mod updates")).size(16),
                    text(if let Some(at) = self.last_at { tf!("Since the game was last launched from here, {when}.", when = age(at)) } else { t!("Launch the game once from here to tell which mods Steam changes between sessions.").to_owned() }).size(12).color(c(p.muted)),
                    text(if self.checking_workshop { t!("Checking the Workshop…") } else if let Some(at) = self.last_check_at { tf!("Workshop checked {when}", when = age(at)) } else { String::new() }).size(11).color(c(p.muted)),
                ]
                .spacing(2)
                .width(Fill),
                button(text(t!("Check the Workshop")).size(13)).padding([8, 14]).on_press(Message::CheckWorkshop).style(move |_, s| pill(p.container_high, p.on_window, s)),
            ]
            .spacing(8)
            .align_y(iced::Center),
        );
        if !self.waiting.is_empty() {
            workshop = workshop.push(section(t!("Not downloaded yet"), tnf!("The Workshop has a newer version of {count} mod than Steam has downloaded. Steam usually fetches it while it's open and the game isn't running.", "The Workshop has newer versions of {count} mods than Steam has downloaded. Steam usually fetches them while it's open and the game isn't running.", count = self.waiting.len()), p));
            for &(index, at) in &self.waiting {
                workshop = workshop.push(mod_row(library, p, index, tf!("Updated on the Workshop {when}", when = age(at))));
            }
            workshop = workshop.push(row![space().width(Fill), button(text(t!("Steam Downloads")).size(12)).padding([6, 12]).on_press(Message::SteamDownloads).style(move |_, s| ghost(p.on_window, s))]);
        }
        if self.since_last.is_empty() {
            workshop = workshop.push(text(if self.last_at.is_some() { t!("Steam hasn't changed any of the enabled mods since then.") } else { String::new() }).size(13).color(c(p.muted)));
        } else {
            workshop = workshop.push(section(t!("Updated since you last played"), tnf!("Steam updated {count} mod since you last launched the game. Read what changed before continuing a campaign: an update can break saves.", "Steam updated {count} mods since you last launched the game. Read what changed before continuing a campaign: an update can break saves.", count = self.since_last.len()), p));
            for &(index, at) in &self.since_last {
                workshop = workshop.push(mod_row(library, p, index, tf!("Updated {when}", when = age(at))));
            }
            workshop = workshop.push(row![space().width(Fill), button(text(t!("Mark as seen")).size(12)).padding([6, 12]).on_press(Message::MarkSeen).style(move |_, s| ghost(p.on_window, s))]);
        }
        if let Some(Err(e)) = &self.published {
            workshop = workshop.push(text(tf!("The Workshop couldn't be checked: {error}", error = e)).size(12).color(c(p.error)));
        }
        let workshop: Element<'a, Message> = container(workshop).padding(16).width(Fill).style(move |_| surface(p.container, p.on_window, 28.0)).into();
        let startup = row![
            toggler(self.startup_check).on_toggle(Message::ToggleStartupCheck).size(20),
            column![text(t!("Check at start-up")).size(14), text(t!("Ask GitHub for a new release whenever DrukhalManager starts. Nothing is downloaded.")).size(12).color(c(p.muted))].width(Fill),
        ]
        .spacing(10)
        .align_y(iced::Center);
        let prereleases = row![
            toggler(self.prereleases).on_toggle(Message::TogglePrereleases).size(20),
            column![text(t!("Offer test versions")).size(14), text(t!("Betas and release candidates, as they're published.")).size(12).color(c(p.muted))].width(Fill),
        ]
        .spacing(10)
        .align_y(iced::Center);
        container(column![head, release, workshop, startup, prereleases].spacing(12)).padding(20).width(Fill).height(Fill).style(move |_| surface(p.container_low, p.on_window, 28.0)).into()
    }
}

/// What to say when an update fails. Flatpak won't let an app update itself
/// into a version that asks for more permissions; only the user can approve
/// those, from a terminal or a software centre.
fn failure(message: &str) -> String {
    if message.to_lowercase().contains("permission") {
        return t!("This update needs a new permission, which only you can approve. Run “flatpak update io.github.dukko.DrukhalManager” in a terminal, or update from your software centre");
    }
    if message.contains("ServiceUnknown") {
        return t!("Flatpak could not ask whether DrukhalManager may update itself. Run “flatpak update io.github.dukko.DrukhalManager” instead");
    }
    tf!("Could not update: {error}", error = message)
}

/// Reads one portal `Progress` signal. `status` is 0 running, 1 nothing to
/// install, 2 done, 3 failed; `progress` is per operation, so it is spread
/// over all of them. Only the Flatpak portal reads signals.
#[cfg(unix)]
fn read_progress(status: Option<u32>, n_ops: Option<u32>, op: Option<u32>, progress: Option<u32>, error_message: Option<&str>) -> Progress {
    match status.unwrap_or(0) {
        1 => Progress::NothingToDo,
        2 => Progress::Done,
        3 => Progress::Failed(error_message.filter(|m| !m.is_empty()).unwrap_or("The update failed").to_owned()),
        _ => {
            let (n_ops, op, progress) = (n_ops.unwrap_or(1).max(1), op.unwrap_or(0), progress.unwrap_or(0).min(100));
            Progress::Running(((op.min(n_ops - 1) * 100 + progress) / n_ops).min(100))
        }
    }
}

/// Flatpak's update portal (`org.freedesktop.portal.Flatpak`): it pulls the
/// release from the repository the app was installed from and needs no extra
/// permission.
#[cfg(unix)]
mod portal {
    use std::collections::HashMap;
    use std::os::fd::OwnedFd;

    use ashpd::flatpak::update_monitor::UpdateOptions;
    use ashpd::flatpak::{CreateUpdateMonitorOptions, Flatpak, SpawnFlags, SpawnOptions};
    use iced::futures::channel::mpsc;
    use iced::futures::{SinkExt, Stream, StreamExt};

    use super::{Progress, read_progress};

    /// Installs the latest release, reporting progress until it finishes.
    pub fn install() -> impl Stream<Item = Progress> {
        iced::stream::channel(16, async |mut out: mpsc::Sender<Progress>| {
            if let Err(e) = run(&mut out).await {
                let _ = out.send(Progress::Failed(e.to_string())).await;
            }
        })
    }

    async fn run(out: &mut mpsc::Sender<Progress>) -> Result<(), ashpd::Error> {
        let monitor = Flatpak::new().await?.create_update_monitor(CreateUpdateMonitorOptions::default()).await?;
        let mut signals = monitor.receive_progress().await?;
        let _ = out.send(Progress::Running(0)).await;
        let updated = monitor.update(None, UpdateOptions::default()).await;
        let mut finished = false;
        if updated.is_ok() {
            while let Some(signal) = signals.next().await {
                let progress = read_progress(signal.status().map(|s| s as u32), signal.n_ops(), signal.op(), signal.progress(), signal.error_message());
                finished = !matches!(progress, Progress::Running(_));
                let _ = out.send(progress).await;
                if finished {
                    break;
                }
            }
        }
        // The monitor is closed whatever happened, so a failed update
        // doesn't leak it; the error below still reaches the page.
        if let Err(e) = monitor.close().await {
            drukhal_core::diagnostics::log!("updates", "Could not close the Flatpak update monitor: {e}");
        }
        updated?;
        if !finished {
            // The progress stream ended without a final status: the update
            // didn't finish, so say so instead of hanging at a percentage.
            let _ = out.send(Progress::Failed(t!("The update ended without saying whether it worked"))).await;
        }
        Ok(())
    }

    /// Starts the installed (just updated) version. The caller then quits;
    /// the new process waits a moment so it doesn't hand itself over to this
    /// one.
    pub async fn relaunch() -> Result<(), String> {
        let portal = Flatpak::new().await.map_err(|e| e.to_string())?;
        let argv = ["sh", "-c", "sleep 1; exec drukhal-manager"];
        portal.spawn("/", &argv, HashMap::<u32, OwnedFd>::new(), HashMap::new(), SpawnFlags::LATEST_VERSION, SpawnOptions::default()).await.map(drop).map_err(|e| e.to_string())
    }
}

#[cfg(not(unix))]
mod portal {
    use iced::futures::Stream;

    use super::Progress;

    pub fn install() -> impl Stream<Item = Progress> {
        iced::futures::stream::once(async { Progress::Failed("Flatpak is only available on Linux".to_owned()) })
    }

    pub async fn relaunch() -> Result<(), String> {
        Err("Flatpak is only available on Linux".to_owned())
    }
}

/// Asks GitHub for the latest release, off the UI thread.
async fn check_release(prereleases: bool) -> Result<Release, String> {
    match tokio::task::spawn_blocking(move || update::latest(prereleases)).await {
        Ok(result) => result,
        Err(_) => Err(t!("The check failed unexpectedly").to_owned()),
    }
}

fn updated_since(library: &Library, times: &HashMap<u64, u64>) -> Vec<(usize, u64)> {
    let Some(last) = &library.last_session else { return Vec::new() };
    let ids = library.enabled_workshop_ids();
    last.updated_since(&ids, times).into_iter().filter_map(|(id, at)| Some((library.state.mods.iter().position(|m| m.descriptor.remote_file_id == Some(id))?, at))).collect()
}

fn section<'a>(title: String, description: String, p: &'a Palette) -> Element<'a, Message> {
    column![text(title).size(14), text(description).size(12).color(c(p.muted))].spacing(2).into()
}

fn mod_row<'a>(library: &'a Library, p: &'a Palette, index: usize, detail: String) -> Element<'a, Message> {
    let Some(m) = library.state.mods.get(index) else {
        return space().into();
    };
    let mut row = row![
        column![text(library.display_name(index)).size(14), text(detail).size(11).color(c(p.muted))].width(Fill),
    ]
    .spacing(8)
    .align_y(iced::Center);
    if let Some(id) = m.descriptor.remote_file_id {
        row = row.push(button(row![icon(icons::LINK, 14, p.on_window), text(t!("Change notes")).size(12)].spacing(4).align_y(iced::Center)).padding([5, 10]).on_press(Message::Notes(id)).style(move |_, s| pill(p.container_high, p.on_window, s)));
    }
    container(row).padding([8, 12]).width(Fill).style(move |_| surface(p.container_high, p.on_window, 28.0)).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn running_progress_is_spread_over_all_operations() {
        assert_eq!(read_progress(Some(0), Some(2), Some(1), Some(50), None), Progress::Running(75));
    }

    #[cfg(unix)]
    #[test]
    fn finished_statuses_are_read() {
        assert_eq!(read_progress(Some(2), None, None, None, None), Progress::Done);
        assert_eq!(read_progress(Some(1), None, None, None, None), Progress::NothingToDo);
    }

    #[cfg(unix)]
    #[test]
    fn failure_carries_the_portals_message_or_a_default() {
        assert_eq!(read_progress(Some(3), None, None, None, Some("no space")), Progress::Failed("no space".into()));
        assert_eq!(read_progress(Some(3), None, None, None, Some("")), Progress::Failed("The update failed".into()));
    }

    #[test]
    fn a_failure_about_permissions_tells_the_user_to_update_by_hand() {
        assert!(failure("Update needs new Permission").contains("flatpak update"));
    }

    #[test]
    fn an_unknown_update_service_tells_the_user_to_update_by_hand() {
        assert!(failure("GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown: nah").contains("flatpak update"));
    }
}
