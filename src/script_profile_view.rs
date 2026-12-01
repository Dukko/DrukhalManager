//! Script performance: the game's own script profile, credited to the
//! enabled mods whose objects the profiled scripts belong to. The game
//! writes `logs/script_profiling_summary.log` after `script_profiler` is
//! used twice in its console; attributing the entries needs the last
//! conflict scan, just as it did in the GTK version.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use drukhal_core::merge::conflicts::Report;
use drukhal_core::paradox::script_profile::{self, Entry};
use iced::widget::{button, column, container, row, scrollable, space, text};
use iced::{Element, Fill};

use crate::library::Library;
use crate::logs_view;
use crate::palette::Palette;
use crate::style::{MONO, c, ghost, icon, icons, surface};
use crate::tool_ui::{banner, note, placeholder};

/// Items listed under each mod, as in the GTK dialog.
const ITEMS_PER_MOD: usize = 15;

/// The rail entry's label while a profile is on disk, with how long ago
/// the game recorded it. `None` hides the entry entirely.
pub fn profile_label(user_dir: &Path) -> Option<String> {
    let when = std::fs::metadata(script_profile::summary_path(user_dir)).and_then(|m| m.modified()).ok()?;
    let seconds = when.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    Some(tf!("Script performance · {when}", when = logs_view::age(seconds)))
}

/// One slow item, with the numbers the game wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub name: String,
    pub ms: f64,
    pub hits: u64,
    pub category: String,
}

/// One mod's share of the profile and its slowest items, slowest first.
#[derive(Debug, Clone, PartialEq)]
pub struct ModTime {
    pub name: String,
    pub ms: f64,
    /// Percent of all profiled time.
    pub share: f64,
    pub items: Vec<Item>,
    /// Items past the ones drawn under the mod.
    pub more: usize,
}

/// The numbers and rows the page draws, worked out once per refresh.
#[derive(Debug, Clone, PartialEq)]
pub struct Data {
    pub total_ms: f64,
    pub in_mods_ms: f64,
    pub in_mods_share: f64,
    pub base_ms: f64,
    pub base_share: f64,
    pub mods: Vec<ModTime>,
    /// How long ago the profile was recorded, already translated.
    pub when: Option<String>,
}

/// Attributes the profile with the core parser and gets it ready for the
/// page: percentages, mod names from the scan, and each mod's slow items.
/// Pure, so it can be tested without a game profile on disk.
pub fn prepare(entries: &[Entry], report: &Report, names: &[String], when: Option<String>) -> Data {
    let profile = script_profile::attribute(entries, report);
    let percent = |ms: f64| ms * 100.0 / profile.total_ms.max(f64::EPSILON);
    let in_mods_ms = profile.total_ms - profile.unmatched_ms;
    let mods = profile
        .mods
        .into_iter()
        .map(|m| {
            let items: Vec<Item> = m
                .items
                .into_iter()
                .map(|item| Item {
                    name: item.entry.name,
                    ms: item.entry.ms,
                    hits: item.entry.hits,
                    category: item.category,
                })
                .collect();
            let more = items.len().saturating_sub(ITEMS_PER_MOD);
            ModTime {
                name: names.get(m.position).cloned().unwrap_or_default(),
                ms: m.ms,
                share: percent(m.ms),
                items,
                more,
            }
        })
        .collect();
    Data {
        total_ms: profile.total_ms,
        in_mods_ms,
        in_mods_share: percent(in_mods_ms),
        base_ms: profile.unmatched_ms,
        base_share: percent(profile.unmatched_ms),
        mods,
        when,
    }
}

pub struct State {
    path: PathBuf,
    /// The file's modification time, to avoid reading it on every refresh.
    modified: Option<SystemTime>,
    entries: Vec<Entry>,
    data: Option<Data>,
    error: Option<String>,
    /// The mods whose items are unfolded.
    open: HashSet<usize>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Refresh,
    Toggle(usize),
}

pub type Notice = Option<(String, bool)>;

impl State {
    pub fn new(library: &Library) -> Self {
        let mut state = Self {
            path: script_profile::summary_path(&library.user_dir),
            modified: None,
            entries: Vec::new(),
            data: None,
            error: None,
            open: HashSet::new(),
        };
        state.refresh(library);
        state
    }

    /// Reads the summary if the game wrote a new one, and credits it using
    /// the last conflict scan. Nothing here can fail the app: a missing or
    /// unreadable file just leaves the page in its empty state.
    pub fn refresh(&mut self, library: &Library) {
        let modified = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if self.modified != modified {
            self.modified = modified;
            match modified {
                None => {
                    self.entries.clear();
                    self.error = None;
                }
                Some(_) => match std::fs::read(&self.path) {
                    Ok(bytes) => {
                        self.entries = script_profile::parse_summary(&String::from_utf8_lossy(&bytes));
                        self.error = None;
                    }
                    Err(e) => {
                        self.entries.clear();
                        self.error = Some(tf!("Could not read the script profile: {error}", error = e));
                    }
                },
            }
        }
        // A profile needs a scan to say which mod owns each script.
        let data = if self.entries.is_empty() {
            None
        } else {
            library.analysis.as_ref().map(|analysis| {
                let when = self
                    .modified
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| logs_view::age(d.as_secs()));
                prepare(&self.entries, &analysis.report, &analysis.names, when)
            })
        };
        self.data = data;
    }

    pub fn update(&mut self, library: &Library, message: Message) -> Notice {
        match message {
            Message::Refresh => {
                self.refresh(library);
                None
            }
            Message::Toggle(i) => {
                if !self.open.remove(&i) {
                    self.open.insert(i);
                }
                None
            }
        }
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let refresh = button(
            row![icon(icons::REFRESH, 16, p.on_window), text(t!("Refresh")).size(13)]
                .spacing(6)
                .align_y(iced::Center),
        )
        .padding([6, 12])
        .on_press(Message::Refresh)
        .style(move |_, s| ghost(p.on_window, s));
        let head = column![
            row![text(t!("Script performance")).size(20), space().width(Fill), refresh]
                .spacing(8)
                .align_y(iced::Center),
            text(t!("How long the game spent in each mod's scripts")).size(13).color(c(p.muted)),
        ]
        .spacing(4);
        let mut body = column![head].spacing(12);
        if let Some(error) = &self.error {
            body = body.push(banner(p, error.clone(), p.error));
        }
        if library.analysis.is_none() {
            body = body.push(banner(p, t!("Open Conflicts once to scan your mods first"), p.warning));
        }
        let page: Element<'a, Message> = match &self.data {
            Some(data) => self.profile(data, p),
            None => placeholder(
                p,
                t!("No Script Profile Yet"),
                t!(
                    "Open the console in Stellaris and type script_profiler. Play for a while, then type it again. The game then writes a profile of how long each script took."
                ),
            ),
        };
        body = body.push(page);
        container(scrollable(body).height(Fill))
            .width(Fill)
            .height(Fill)
            .padding([8, 12])
            .style(move |_| surface(p.container_low, p.on_window, 28.0))
            .into()
    }

    fn profile<'a>(&'a self, data: &'a Data, p: &'a Palette) -> Element<'a, Message> {
        let seconds = format!("{:.1}", data.total_ms / 1000.0);
        let share = format!("{:.0}", data.in_mods_share);
        let description = match &data.when {
            Some(when) => tf!(
                "{seconds} s profiled, {share}% of it in your mods, recorded {when}",
                seconds = seconds,
                share = share,
                when = when.as_str()
            ),
            None => tf!("{seconds} s profiled, {share}% of it in your mods", seconds = seconds, share = share),
        };
        let base = tf!(
            "{ms} ms · {share}%",
            ms = format!("{:.0}", data.base_ms),
            share = format!("{:.0}", data.base_share)
        );
        let summary = container(
            column![
                text(description).size(14),
                note(
                    p,
                    t!("A mod that replaces the game's own scripts is credited with their time too, so a high number isn't always the mod's fault."),
                    p.muted
                ),
                row![
                    text(t!("The base game")).size(14),
                    space().width(Fill),
                    text(base).font(MONO).size(12).color(c(p.muted))
                ]
                .spacing(8)
                .align_y(iced::Center),
            ]
            .spacing(8),
        )
        .padding([14, 16])
        .width(Fill)
        .style(move |_| surface(p.container, p.on_window, 28.0));

        let mut mods = column![container(text(t!("Mods")).size(12).color(c(p.accent))).padding([8, 2])].spacing(6);
        for (i, m) in data.mods.iter().enumerate() {
            let open = self.open.contains(&i);
            let head = container(
                button(
                    row![
                        icon(if open { icons::DOWN_ARROW } else { icons::NEXT }, 16, p.muted),
                        text(&m.name).size(14),
                        space().width(Fill),
                        text(tf!("{ms} ms · {share}%", ms = format!("{:.0}", m.ms), share = format!("{:.1}", m.share)))
                            .font(MONO)
                            .size(12)
                            .color(c(p.muted)),
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                )
                .padding([8, 12])
                .width(Fill)
                .on_press(Message::Toggle(i))
                .style(move |_, s| ghost(p.on_window, s)),
            )
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 20.0));
            mods = mods.push(head);
            if open {
                for item in m.items.iter().take(ITEMS_PER_MOD) {
                    let detail = tf!(
                        "{ms} ms · {hits} · {category}",
                        ms = format!("{:.1}", item.ms),
                        hits = tnf!("{count} hit", "{count} hits", count = item.hits),
                        category = item.category.as_str()
                    );
                    mods = mods.push(container(column![text(&item.name).size(13), text(detail).size(12).color(c(p.muted))].spacing(2)).padding([8, 16]));
                }
                if m.more > 0 {
                    mods = mods.push(
                        container(
                            text(tnf!("…and {count} more item", "…and {count} more items", count = m.more))
                                .size(12)
                                .color(c(p.muted)),
                        )
                        .padding([6, 16]),
                    );
                }
            }
        }
        column![summary, mods].spacing(12).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drukhal_core::merge::conflicts::Definition;
    use std::collections::BTreeMap;

    /// The game pads names to 100 columns before the time and hit count.
    fn line(name: &str, ms: f64, hits: u64) -> String {
        format!("{name:<100.100} {ms:13.3}ms {hits:6}")
    }

    fn report() -> Report {
        let mut defined = BTreeMap::new();
        defined.insert(
            ("events".to_owned(), "ancrel.1004".to_owned()),
            vec![Definition {
                mod_position: 0,
                file: "events/ancrel.txt".to_owned(),
            }],
        );
        Report { defined, ..Default::default() }
    }

    #[test]
    fn credits_the_profile_and_prepares_the_summary() {
        let text = [
            "[20:24:19][pdx_profiling.cpp:450]: Node, Total Time, Hits".to_owned(),
            line("event.ancrel.1004.immediate.effect", 12.5, 152),
            line("event.ancrel.1004.option.effect", 3.25, 7),
            line("event.uncovered.1.immediate", 7.0, 3),
        ]
        .join("\n");
        let entries = script_profile::parse_summary(&text);
        let names = vec!["Ancient Cache".to_owned(), "Another Mod".to_owned()];

        let data = prepare(&entries, &report(), &names, Some("today".to_owned()));

        assert_eq!(data.total_ms, 22.75);
        assert_eq!(data.in_mods_ms, 15.75);
        assert_eq!(data.base_ms, 7.0);
        assert!((data.in_mods_share - 69.23).abs() < 0.01);
        assert!((data.base_share - 30.77).abs() < 0.01);
        assert_eq!(data.when.as_deref(), Some("today"));
        assert_eq!(data.mods.len(), 1);
        assert_eq!(data.mods[0].name, "Ancient Cache");
        assert_eq!(data.mods[0].ms, 15.75);
        assert_eq!(
            data.mods[0].items,
            [
                Item {
                    name: "event.ancrel.1004.immediate.effect".into(),
                    ms: 12.5,
                    hits: 152,
                    category: "events".into()
                },
                Item {
                    name: "event.ancrel.1004.option.effect".into(),
                    ms: 3.25,
                    hits: 7,
                    category: "events".into()
                },
            ]
        );
        assert_eq!(data.mods[0].more, 0);
    }

    #[test]
    fn keeps_only_the_fifteen_slowest_items_under_a_mod() {
        let entries: Vec<Entry> = (0..17u64)
            .map(|i| Entry {
                name: format!("event.ancrel.1004.effect{i}"),
                ms: (i + 1) as f64,
                hits: i,
            })
            .collect();
        let names = vec!["Ancient Cache".to_owned()];

        let data = prepare(&entries, &report(), &names, None);

        assert_eq!(data.mods[0].items.len(), 17);
        assert_eq!(data.mods[0].more, 2);
        assert_eq!(data.mods[0].items[0].ms, 17.0, "slowest first");
        assert_eq!(data.mods[0].items[0].hits, 16);
    }
}
