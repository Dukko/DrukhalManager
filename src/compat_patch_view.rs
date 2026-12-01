//! Find Compatibility Patches: asks Steam which Workshop items list each
//! enabled mod as required, and suggests those whose required items are all
//! enabled and that aren't installed. The cache and the HTTP calls live in
//! `drukhal-core`; this module keeps the dialog and the background search.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use drukhal_core::diagnostics;
use drukhal_core::mods::patches::{self, Cache, Suggestion};
use drukhal_core::paradox::workshop::{self, Dependent};
use drukhal_core::{platform, secrets};
use iced::widget::{button, column, container, mouse_area, opaque, progress_bar, row, scrollable, slider, space, stack, text, toggler, tooltip};
use iced::{Background, Color, Element, Fill, Length, Shadow, Task, Vector};

use crate::library::Library;
use crate::logs_view::age;
use crate::palette::Palette;
use crate::style::{c, chip, ghost, icon, icons, pill, surface};

/// What the search reports, one message per mod plus a final one.
#[derive(Debug, Clone)]
pub enum Progress {
    Found { id: u64, found: Vec<Dependent> },
    NoKey,
    Failed(String),
    Done,
}

#[derive(Debug, Clone)]
pub enum Message {
    Open,
    Close,
    /// The ↻ button: ask Steam again, including mods whose answer is fresh.
    SearchAgain,
    Search {
        run: u64,
        progress: Progress,
    },
    Weeks(u32),
    ShowAll(bool),
    Dismiss(u64),
    Undo,
    RestoreDismissed,
    ReloadMods,
    OpenWorkshop(u64),
    /// The app opens Preferences, where the Steam key is set.
    OpenPreferences,
}

/// Something the window, rather than this dialog, has to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    None,
    OpenPreferences,
}

/// A suggestion with the names of the mods it needs, read while the library
/// is at hand, so a row can be drawn without borrowing it again.
struct Row {
    suggestion: Suggestion,
    names: Vec<String>,
}

struct Problem {
    title: String,
    description: String,
    /// A rejected key gets Try Again; a missing one gets Open Preferences.
    retry: bool,
}

enum Phase {
    Searching { done: usize, total: usize },
    Results(Vec<Row>),
    Problem(Problem),
}

struct Sheet {
    /// Results from an earlier search are ignored after a close or refresh.
    run: u64,
    cancel: Arc<AtomicBool>,
    phase: Phase,
    /// Saved here too, so the slider doesn't wait on a settings write.
    weeks: u32,
    /// Show items whose names or tags don't say they're patches.
    show_all: bool,
    /// The last dismissal, for Undo.
    dismissed: Option<(u64, String)>,
}

pub struct State {
    /// Answers kept between openings, so a second search is usually instant.
    cache: Cache,
    sheet: Option<Sheet>,
    run: u64,
    /// Whether the in-memory cache still needs writing to disk.
    dirty: bool,
}

/// The slider's range, in weeks: a month to five years.
const MIN_WEEKS: u32 = 4;
const MAX_WEEKS: u32 = 260;

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            cache: Cache::load(&Cache::path()),
            sheet: None,
            run: 0,
            dirty: false,
        }
    }

    /// Whether the dialog is open.
    pub fn is_open(&self) -> bool {
        self.sheet.is_some()
    }

    /// Escape closes the dialog, stopping a search if one is running.
    pub fn escape(&mut self) -> bool {
        if self.sheet.is_none() {
            return false;
        }
        self.close();
        true
    }

    pub fn close(&mut self) {
        if let Some(sheet) = self.sheet.take() {
            sheet.cancel.store(true, Ordering::Relaxed);
        }
        // In-flight results are ignored from now on.
        self.run = self.run.wrapping_add(1);
        self.save_cache();
    }

    fn save_cache(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        if let Err(e) = self.cache.save(&Cache::path()) {
            diagnostics::log!("patches", "Could not save the Workshop dependents: {e}");
        }
    }

    /// What the cache knows, with the needs' names read from the library.
    fn rows(&self, library: &Library) -> Vec<Row> {
        patches::suggest(&self.cache, &library.state.mods, &library.state.enabled, &library.settings.dismissed_patches)
            .into_iter()
            .map(|suggestion| {
                let names = suggestion
                    .needs
                    .iter()
                    .filter_map(|&i| library.state.mods.get(i).map(|_| library.display_name(i).to_owned()))
                    .collect();
                Row { suggestion, names }
            })
            .collect()
    }

    fn set_results(&mut self, library: &Library) {
        let rows = self.rows(library);
        if let Some(sheet) = &mut self.sheet {
            sheet.phase = Phase::Results(rows);
        }
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Option<(String, bool)>, Effect) {
        let mut notice = None;
        let mut effect = Effect::None;
        let task = match message {
            Message::Open => {
                if self.sheet.is_none() {
                    self.run = self.run.wrapping_add(1);
                    let weeks = library.settings.patch_weeks.clamp(MIN_WEEKS, MAX_WEEKS);
                    self.sheet = Some(Sheet {
                        run: self.run,
                        cancel: Arc::default(),
                        phase: Phase::Searching { done: 0, total: 0 },
                        weeks,
                        show_all: false,
                        dismissed: None,
                    });
                }
                self.search(library, false)
            }
            Message::Close => {
                self.close();
                // The slider saves when the dialog closes, not on each drag.
                if let Err(e) = library.save_settings() {
                    notice = Some((e, true));
                }
                Task::none()
            }
            Message::SearchAgain => self.search(library, true),
            Message::Search { run, progress } => {
                if run != self.run {
                    return (Task::none(), None, Effect::None);
                }
                let finished = matches!(progress, Progress::Done);
                if let Some(sheet) = self.sheet.as_mut() {
                    match progress {
                        Progress::Found { id, found } => {
                            self.cache.update(id, found);
                            self.dirty = true;
                            if let Phase::Searching { done, .. } = &mut sheet.phase {
                                *done += 1;
                            }
                        }
                        Progress::NoKey => {
                            sheet.cancel.store(true, Ordering::Relaxed);
                            sheet.phase = Phase::Problem(Problem {
                                title: t!("A Steam Web API Key Is Needed"),
                                description: t!("Steam tells only apps with a key which Workshop items need a mod. Add yours in Preferences › Steam."),
                                retry: false,
                            });
                        }
                        Progress::Failed(e) => {
                            sheet.cancel.store(true, Ordering::Relaxed);
                            diagnostics::log!("patches", "Could not search the Workshop: {e}");
                            sheet.phase = Phase::Problem(Problem {
                                title: t!("Couldn't Search the Workshop"),
                                description: tf!("{error}. What was found so far is kept.", error = &e),
                                retry: true,
                            });
                        }
                        Progress::Done => {}
                    }
                }
                if finished {
                    // What was found is kept even if the dialog was closed.
                    self.save_cache();
                    if matches!(self.sheet.as_ref().map(|sheet| &sheet.phase), Some(Phase::Searching { .. })) {
                        self.set_results(library);
                    }
                }
                Task::none()
            }
            Message::Weeks(weeks) => {
                let weeks = weeks.clamp(MIN_WEEKS, MAX_WEEKS);
                if let Some(sheet) = &mut self.sheet {
                    sheet.weeks = weeks;
                }
                library.settings.patch_weeks = weeks;
                Task::none()
            }
            Message::ShowAll(on) => {
                if let Some(sheet) = &mut self.sheet {
                    sheet.show_all = on;
                }
                Task::none()
            }
            Message::Dismiss(id) => {
                let mut title = String::new();
                if let Some(sheet) = &mut self.sheet
                    && let Phase::Results(rows) = &mut sheet.phase
                    && let Some(at) = rows.iter().position(|row| row.suggestion.item.id == id)
                {
                    title = row_title(&rows[at].suggestion);
                    sheet.dismissed = Some((id, title.clone()));
                    rows.remove(at);
                }
                library.settings.dismissed_patches.insert(id);
                notice = match library.save_settings() {
                    Ok(()) => Some((tf!("Dismissed “{title}”", title = title), false)),
                    Err(e) => Some((e, true)),
                };
                Task::none()
            }
            Message::Undo => {
                let restored = self.sheet.as_ref().and_then(|sheet| sheet.dismissed.as_ref()).map(|(id, _)| *id);
                if let Some(id) = restored {
                    library.settings.dismissed_patches.remove(&id);
                    if let Some(sheet) = &mut self.sheet {
                        sheet.dismissed = None;
                    }
                    self.set_results(library);
                    if let Err(e) = library.save_settings() {
                        notice = Some((e, true));
                    }
                }
                Task::none()
            }
            Message::RestoreDismissed => {
                library.settings.dismissed_patches.clear();
                if let Some(sheet) = &mut self.sheet {
                    sheet.dismissed = None;
                }
                self.set_results(library);
                if let Err(e) = library.save_settings() {
                    notice = Some((e, true));
                }
                Task::none()
            }
            Message::ReloadMods => {
                notice = match library.reload_mods() {
                    Ok(summary) => {
                        self.set_results(library);
                        Some((summary, false))
                    }
                    Err(e) => Some((e, true)),
                };
                Task::none()
            }
            Message::OpenWorkshop(id) => {
                // Steam is where the player is signed in to subscribe; in
                // the browser if Steam doesn't take the link.
                let steam = format!("steam://url/CommunityFilePage/{id}");
                notice = match platform::open(&steam) {
                    Ok(()) => Some((t!("Opened the Workshop page in Steam"), false)),
                    Err(_) => Some(match platform::open(&workshop::page_url(id)) {
                        Ok(()) => (t!("Opened the Workshop page in your browser"), false),
                        Err(e) => (tf!("Could not open the Workshop page: {error}", error = e), true),
                    }),
                };
                Task::none()
            }
            Message::OpenPreferences => {
                self.close();
                let _ = library.save_settings();
                effect = Effect::OpenPreferences;
                Task::none()
            }
        };
        (task, notice.filter(|(message, _)| !message.is_empty()), effect)
    }

    /// Starts (or restarts) the search. Blocks only in spawned tasks.
    fn search(&mut self, library: &Library, again: bool) -> Task<Message> {
        let ids = patches::enabled_ids(&library.state.mods, &library.state.enabled);
        if ids.is_empty() {
            if let Some(sheet) = &mut self.sheet {
                sheet.phase = Phase::Problem(Problem {
                    title: t!("No Workshop Mods Enabled"),
                    description: t!("Patches are found through the Workshop mods you run"),
                    retry: false,
                });
            }
            return Task::none();
        }
        let stale = self.cache.stale(&ids, again);
        if stale.is_empty() {
            self.set_results(library);
            return Task::none();
        }
        if let Err(e) = library.save_settings() {
            diagnostics::log!("patches", "Could not save the patch settings: {e}");
        }
        // A refresh cancels the previous run, though its task keeps running.
        self.run = self.run.wrapping_add(1);
        let Some(sheet) = self.sheet.as_mut() else { return Task::none() };
        sheet.run = self.run;
        sheet.cancel = Arc::new(AtomicBool::new(false));
        sheet.phase = Phase::Searching { done: 0, total: stale.len() };
        let (run, cancel) = (sheet.run, sheet.cancel.clone());
        let in_file = library.settings.steam_key.clone();
        Task::stream(iced::stream::channel(
            8,
            move |mut out: iced::futures::channel::mpsc::Sender<Message>| async move {
                let Some(key) = steam_key(in_file) else {
                    let _ = out.try_send(Message::Search {
                        run,
                        progress: Progress::NoKey,
                    });
                    return;
                };
                for id in stale {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let asked = key.clone();
                    let result = tokio::task::spawn_blocking(move || workshop::dependents(&asked, id)).await;
                    let progress = match result {
                        Ok(Ok(found)) => Progress::Found { id, found },
                        Ok(Err(e)) => Progress::Failed(e),
                        Err(_) => Progress::Failed(t!("The search failed unexpectedly").to_owned()),
                    };
                    let failed = matches!(progress, Progress::Failed(_));
                    if out.try_send(Message::Search { run, progress }).is_err() || failed {
                        return;
                    }
                }
                let _ = out.try_send(Message::Search { run, progress: Progress::Done });
            },
        ))
    }

    /// The dialog over the window, while it's open.
    pub fn overlay<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.sheet.as_ref()?;
        let count = patches::enabled_ids(&library.state.mods, &library.state.enabled).len();
        let subtitle = tnf!(
            "For {count} enabled mod from the Workshop",
            "For {count} enabled mods from the Workshop",
            count = count
        );
        let searching = matches!(sheet.phase, Phase::Searching { .. });
        let refresh = button(icon(icons::REFRESH, 17, p.on_window))
            .padding(10)
            .on_press_maybe((!searching).then_some(Message::SearchAgain))
            .style(move |_, s| ghost(p.on_window, s));
        let header = row![
            column![text(t!("Compatibility Patches")).size(20), text(subtitle).size(12).color(c(p.muted))]
                .spacing(2)
                .width(Fill),
            tooltip(
                refresh,
                container(text(t!("Search Again")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 20.0)),
                tooltip::Position::Bottom
            ),
            button(text(t!("Close")).size(13))
                .padding([8, 14])
                .on_press(Message::Close)
                .style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center);

        let body: Element<'a, Message> = match &sheet.phase {
            Phase::Searching { done, total } => {
                let caption = if *total == 0 {
                    t!("Searching the Workshop")
                } else {
                    tf!("Checked {done} of {total} mods", done = done, total = total)
                };
                column![
                    icon(icons::SEARCH, 26, p.accent),
                    text(t!("Searching the Workshop")).size(17),
                    text(caption).size(13).color(c(p.muted)),
                    progress_bar(0.0..=*total as f32, *done as f32).girth(6),
                ]
                .spacing(8)
                .align_x(iced::Center)
                .into()
            }
            Phase::Problem(problem) => {
                let mut body = column![text(&problem.title).size(17), text(&problem.description).size(13).color(c(p.muted))]
                    .spacing(10)
                    .align_x(iced::Center);
                let action = if problem.retry {
                    button(text(t!("Try Again")).size(14))
                        .padding([9, 18])
                        .on_press(Message::SearchAgain)
                        .style(move |_, s| pill(p.container_high, p.on_window, s))
                } else {
                    button(text(t!("Open Preferences")).size(14).color(c(p.on_accent)))
                        .padding([9, 18])
                        .on_press(Message::OpenPreferences)
                        .style(move |_, s| pill(p.accent, p.on_accent, s))
                };
                body = body.push(action);
                body.into()
            }
            Phase::Results(rows) => self.results(library, p, sheet, rows),
        };
        let card = container(column![header, container(body).height(Fill)].spacing(12))
            .padding(22)
            .width(720)
            .max_height(760)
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
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }

    /// The filters and the suggestions that pass them.
    fn results<'a>(&'a self, library: &'a Library, p: &'a Palette, sheet: &'a Sheet, rows: &'a [Row]) -> Element<'a, Message> {
        let weeks = sheet.weeks;
        let (visible, too_old) = filter_rows(rows, weeks, sheet.show_all);
        let shown = visible.len();
        let list = column(visible.into_iter().map(|data| self.patch_row(p, data))).spacing(2);
        let options = column![
            column![
                text(t!("Updated Within")).size(14),
                text(t!("Patches for recent versions of the mods you run are usually updated with them, so older ones are hidden. Some mods that haven't been updated in years still work fine, but this list is meant for recent compatibility patches.")).size(12).color(c(p.muted)),
            ]
            .spacing(2),
            row![
                slider(MIN_WEEKS..=MAX_WEEKS, weeks, Message::Weeks).step(1_u32).width(220),
                text(weeks_text(weeks)).size(13).color(c(p.muted)),
            ]
            .spacing(12)
            .align_y(iced::Center),
            row![
                toggler(sheet.show_all).on_toggle(Message::ShowAll).size(20),
                column![
                    text(t!("Show Everything That Needs Only Enabled Mods")).size(14),
                    text(t!("Also items whose names don't say they're patches")).size(12).color(c(p.muted)),
                ]
                .spacing(2)
                .width(Fill),
            ]
            .spacing(10)
            .align_y(iced::Center),
        ]
        .spacing(10);
        let heading = column![
            text(if shown == 0 {
                t!("Nothing to Suggest")
            } else {
                tnf!("{count} Suggestion", "{count} Suggestions", count = shown)
            })
            .size(15),
            text(if too_old == 0 {
                t!("Every patch found for your enabled mods is installed or dismissed")
            } else {
                tnf!(
                    "{count} patch for your enabled mods has not been updated within {weeks}",
                    "{count} patches for your enabled mods have not been updated within {weeks}",
                    count = too_old,
                    weeks = weeks_text(weeks)
                )
            })
            .size(12)
            .color(c(p.muted)),
        ]
        .spacing(2);
        let mut bottom = row![].spacing(8).align_y(iced::Center);
        if let Some((_, title)) = &sheet.dismissed {
            bottom = bottom.push(
                row![
                    text(tf!("Dismissed “{title}”", title = title)).size(12).color(c(p.muted)),
                    button(text(t!("Undo")).size(13))
                        .padding([5, 10])
                        .on_press(Message::Undo)
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(8)
                .align_y(iced::Center),
            );
        }
        let dismissed = library.settings.dismissed_patches.len();
        if dismissed > 0 {
            bottom = bottom.push(
                button(
                    text(tnf!(
                        "Show {count} Dismissed Item Again",
                        "Show {count} Dismissed Items Again",
                        count = dismissed
                    ))
                    .size(13),
                )
                .padding([7, 14])
                .on_press(Message::RestoreDismissed)
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
            );
        }
        bottom = bottom.push(space().width(Fill));
        bottom = bottom.push(
            button(
                row![icon(icons::REFRESH, 15, p.on_window), text(t!("Reload Mods")).size(13)]
                    .spacing(6)
                    .align_y(iced::Center),
            )
            .padding([8, 14])
            .on_press(Message::ReloadMods)
            .style(move |_, s| pill(p.container, p.on_window, s)),
        );
        column![
            container(options)
                .padding(14)
                .width(Fill)
                .style(move |_| surface(p.container, p.on_window, 28.0)),
            heading,
            scrollable(list).height(Length::Fill),
            bottom,
        ]
        .spacing(10)
        .into()
    }

    /// One Workshop item: what it needs, subscribers, update time, tags, and
    /// buttons to open its page or dismiss the suggestion.
    fn patch_row<'a>(&'a self, p: &'a Palette, data: &'a Row) -> Element<'a, Message> {
        let item = &data.suggestion.item;
        let title = row_title(&data.suggestion);
        let mut facts = vec![tf!(
            "{count} {kind}",
            count = thousands(item.subscriptions),
            kind = tn!("subscriber", "subscribers", item.subscriptions)
        )];
        if item.updated > 0 {
            facts.push(tf!("updated {when}", when = age(item.updated)));
        }
        let subtitle = [needs(&data.names), facts.join(" · ")];
        let tags: Vec<Element<'a, Message>> = item.tags.iter().take(6).map(|tag| chip(tag.as_str(), p.muted)).collect();
        let open = button(icon(icons::LINK, 16, p.accent))
            .padding([6, 8])
            .on_press(Message::OpenWorkshop(item.id))
            .style(move |_, s| pill(p.container, p.on_window, s));
        let dismiss = button(text(t!("Dismiss")).size(12))
            .padding([6, 10])
            .on_press(Message::Dismiss(item.id))
            .style(move |_, s| ghost(p.muted, s));
        container(
            row![
                column![
                    text(title).size(14),
                    text(subtitle.join("\n")).size(12).color(c(p.muted)),
                    row(tags).spacing(4).wrap()
                ]
                .spacing(4)
                .width(Fill),
                tooltip(
                    open,
                    container(text(t!("Open Workshop Page")).size(12))
                        .padding([6, 10])
                        .style(move |_| surface(p.container_high, p.on_window, 20.0)),
                    tooltip::Position::Left
                ),
                dismiss,
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .padding([10, 12])
        .width(Fill)
        .style(move |_| surface(p.container, p.on_window, 28.0))
        .into()
    }
}

/// The rows that pass the name filter and were updated within `weeks`, and
/// how many passing the name filter were left out for being older. Old rows
/// stay in `rows` so the slider can bring them back without asking Steam again.
fn filter_rows(rows: &[Row], weeks: u32, show_all: bool) -> (Vec<&Row>, usize) {
    let (recent, old): (Vec<&Row>, Vec<&Row>) = rows
        .iter()
        .filter(|r| show_all || r.suggestion.patch)
        .partition(|r| r.suggestion.updated_within(weeks));
    (recent, old.len())
}

/// The key the user set in Preferences, or the older copy in settings.
fn steam_key(in_file: String) -> Option<String> {
    secrets::get(secrets::STEAM)
        .ok()
        .flatten()
        .into_iter()
        .chain([in_file])
        .map(|key| key.trim().to_owned())
        .find(|key| !key.is_empty())
}

/// The title shown for an item, named by id when Steam gave no title.
fn row_title(suggestion: &Suggestion) -> String {
    let item = &suggestion.item;
    if item.title.is_empty() {
        tf!("Workshop item {id}", id = item.id)
    } else {
        item.title.clone()
    }
}

/// "26 weeks", or in years when it's whole years.
fn weeks_text(weeks: u32) -> String {
    match weeks {
        52 => t!("1 year"),
        w if w % 52 == 0 => tnf!("{count} year", "{count} years", count = w / 52),
        w => tnf!("{count} week", "{count} weeks", count = w),
    }
}

/// "Needs A and B, both enabled".
fn needs(names: &[String]) -> String {
    let list = match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => tf!("{list} and {last}", list = rest.join(", "), last = last),
    };
    let all = match names.len() {
        1 => t!("enabled"),
        2 => t!("both enabled"),
        _ => t!("all enabled"),
    };
    tf!("Needs {list}, {status}", list = list, status = all)
}

/// 12345 as "12,345".
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_what_a_patch_needs() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(needs(&names(&["Giga"])), "Needs Giga, enabled");
        assert_eq!(needs(&names(&["Giga", "ACOT"])), "Needs Giga and ACOT, both enabled");
        assert_eq!(needs(&names(&["A", "B", "C"])), "Needs A, B and C, all enabled");
    }

    #[test]
    fn writes_the_age_and_the_subscribers() {
        assert_eq!(weeks_text(26), "26 weeks");
        assert_eq!(weeks_text(52), "1 year");
        assert_eq!(weeks_text(104), "2 years");
        assert_eq!(thousands(7), "7");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    fn row_updated(id: u64, weeks_ago: u64, patch: bool) -> Row {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let item = Dependent {
            id,
            title: String::new(),
            requires: Vec::new(),
            subscriptions: 0,
            updated: now - weeks_ago * 7 * 24 * 3600,
            tags: Vec::new(),
        };
        Row {
            suggestion: Suggestion { item, needs: vec![0], patch },
            names: Vec::new(),
        }
    }

    #[test]
    fn drops_rows_older_than_the_window_whatever_their_kind() {
        let rows = [row_updated(1, 0, true), row_updated(2, 100, true), row_updated(3, 100, false)];
        let ids = |rows: Vec<&Row>| rows.iter().map(|r| r.suggestion.item.id).collect::<Vec<_>>();

        let (shown, hidden) = filter_rows(&rows, 30, false);
        assert_eq!((ids(shown), hidden), (vec![1], 1), "the old non-patch isn't counted without the toggle");

        let (shown, hidden) = filter_rows(&rows, 30, true);
        assert_eq!((ids(shown), hidden), (vec![1], 2));
    }
}
