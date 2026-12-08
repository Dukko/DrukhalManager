//! Post-Update Checklist, Patch Health verification (`validate_dir`), and
//! latest crash dump diagnostics shown on the dedicated top-level Health tab.

use std::path::PathBuf;

use drukhal_core::merge::patch::{self, PatchReport};
use drukhal_core::paradox::crash::{self, CrashReport};
use iced::widget::{button, column, container, row, scrollable, space, text};
use iced::{Border, Element, Fill, Task};

use crate::library::Library;
use crate::palette::{Palette, Rgb};
use crate::style::{DISPLAY, MONO, alpha, c, card, centered, chip, filled_chip, ghost, icon, icons, pill, surface};

const TOTAL_STEPS: usize = 7;

#[derive(Debug, Clone)]
pub struct Summary<'a> {
    pub game_version: Option<&'a str>,
    pub update_versions: Option<(String, String)>,
    pub enabled_count: usize,
    pub outdated_count: usize,
    pub workshop_updates_count: usize,
    pub stale_merges_count: usize,
    pub behind_count: Option<usize>,
    pub script_issues_count: Option<usize>,
    pub has_scan: bool,
    pub active_collection: &'a str,
    pub pinned_last: bool,
    pub patch_exists: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    SnapshotCollection,
    OpenOutdatedMods,
    OpenUpdates,
    OpenPatch,
    OpenBehind,
    OpenScriptCheck,
    OpenLogs,
    OpenCrashHunt,
    ScanConflicts,
}

#[derive(Debug, Clone)]
pub enum Message {
    RunPatchCheck,
    PatchChecked(Result<PatchReport, String>),
    TogglePatchDetails,
    RefreshCrash,
    CrashLoaded(Option<CrashReport>),
    Act(Action),
}

pub struct State {
    patch_checking: bool,
    patch_report: Option<Result<PatchReport, String>>,
    patch_details_open: bool,
    crash_loading: bool,
    latest_crash: Option<CrashReport>,
    snapshotted: bool,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            patch_checking: false,
            patch_report: None,
            patch_details_open: false,
            crash_loading: false,
            latest_crash: None,
            snapshotted: false,
        }
    }

    pub fn mark_snapshotted(&mut self) {
        self.snapshotted = true;
    }

    pub fn refresh(&mut self, library: &mut Library) -> Task<Message> {
        let mut tasks = Vec::new();
        if !self.crash_loading {
            self.crash_loading = true;
            tasks.push(load_crash_task(library.user_dir.clone()));
        }
        let target = library.patch_target();
        let root = target.root(&library.user_dir);
        if root.is_dir() && !self.patch_checking {
            self.patch_checking = true;
            let roots = library.stale_roots();
            tasks.push(validate_patch_task(root, roots));
        }
        Task::batch(tasks)
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Option<Action>) {
        match message {
            Message::RunPatchCheck => {
                if self.patch_checking {
                    return (Task::none(), None);
                }
                let root = library.patch_target().root(&library.user_dir);
                if !root.is_dir() {
                    self.patch_report = None;
                    return (Task::none(), None);
                }
                self.patch_checking = true;
                let roots = library.stale_roots();
                (validate_patch_task(root, roots), None)
            }
            Message::PatchChecked(result) => {
                self.patch_checking = false;
                self.patch_report = Some(result);
                (Task::none(), None)
            }
            Message::TogglePatchDetails => {
                self.patch_details_open = !self.patch_details_open;
                (Task::none(), None)
            }
            Message::RefreshCrash => {
                if self.crash_loading {
                    return (Task::none(), None);
                }
                self.crash_loading = true;
                (load_crash_task(library.user_dir.clone()), None)
            }
            Message::CrashLoaded(report) => {
                self.crash_loading = false;
                self.latest_crash = report;
                (Task::none(), None)
            }
            Message::Act(action) => (Task::none(), Some(action)),
        }
    }

    pub fn header_actions<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let check = button(centered(
            row![
                icon(icons::REFRESH, 16, p.on_window),
                text(if self.patch_checking { t!("Checking…") } else { t!("Run Health Check") }).size(14)
            ]
            .spacing(8)
            .align_y(iced::Center),
            40.0,
        ))
        .padding([0, 16])
        .on_press_maybe((!self.patch_checking).then_some(Message::RunPatchCheck))
        .style(move |_, s| pill(p.container_high, p.on_window, s));

        let snap = button(centered(
            row![
                icon(icons::COLLECTIONS, 16, p.on_accent),
                text(t!("Snapshot Collection")).size(14).color(c(p.on_accent))
            ]
            .spacing(8)
            .align_y(iced::Center),
            40.0,
        ))
        .padding([0, 18])
        .on_press(Message::Act(Action::SnapshotCollection))
        .style(move |_, s| pill(p.accent, p.on_accent, s));

        row![check, snap].spacing(10).align_y(iced::Center).into()
    }

    pub fn status(&self, summary: &Summary<'_>) -> String {
        let done = completed_steps(self, summary);
        tf!(
            "{done} of {total} checks clear · Collection: {collection}",
            done = done,
            total = TOTAL_STEPS,
            collection = summary.active_collection
        )
    }

    pub fn view<'a>(&'a self, summary: &Summary<'a>, p: &'a Palette) -> Element<'a, Message> {
        let done = completed_steps(self, summary);
        let hero = self.hero_banner(summary, done, p);

        let steps = column![
            self.step_card(
                p,
                1,
                if self.snapshotted { StepTone::Clear } else { StepTone::Info },
                t!("Snapshot active collection"),
                if self.snapshotted {
                    tf!(
                        "Saved a backup snapshot of “{collection}” ({count} enabled mods) before changes.",
                        collection = summary.active_collection,
                        count = summary.enabled_count
                    )
                } else {
                    tf!(
                        "Save a fallback copy of “{collection}” ({count} enabled mods) and your merged patch.",
                        collection = summary.active_collection,
                        count = summary.enabled_count
                    )
                },
                if self.snapshotted { t!("Snapshot again") } else { t!("Snapshot Collection") },
                Message::Act(Action::SnapshotCollection),
            ),
            self.step_card(
                p,
                2,
                if summary.outdated_count == 0 { StepTone::Clear } else { StepTone::Warn },
                t!("Triage outdated mods"),
                if summary.outdated_count == 0 {
                    tf!(
                        "All {count} enabled mods declare compatibility with {game}.",
                        count = summary.enabled_count,
                        game = summary.game_version.unwrap_or("Stellaris")
                    )
                } else {
                    tnf!(
                        "{count} enabled mod targets an older Stellaris version.",
                        "{count} enabled mods target an older Stellaris version.",
                        count = summary.outdated_count
                    )
                },
                t!("Open Outdated Mods"),
                Message::Act(Action::OpenOutdatedMods),
            ),
            self.step_card(
                p,
                3,
                if summary.workshop_updates_count == 0 {
                    StepTone::Clear
                } else {
                    StepTone::Warn
                },
                t!("Inspect Workshop updates"),
                if summary.workshop_updates_count == 0 {
                    t!("No recent Workshop mod updates or pending Steam downloads detected.")
                } else {
                    tnf!(
                        "{count} enabled mod updated recently or has a newer Workshop version.",
                        "{count} enabled mods updated recently or have newer Workshop versions.",
                        count = summary.workshop_updates_count
                    )
                },
                t!("View Updates"),
                Message::Act(Action::OpenUpdates),
            ),
            self.step_card(
                p,
                4,
                if summary.stale_merges_count == 0 { StepTone::Clear } else { StepTone::Warn },
                t!("Update stale patch merges"),
                if !summary.patch_exists {
                    t!("No merged patch folder created yet.")
                } else if summary.stale_merges_count == 0 {
                    t!("Every saved merge matches its source mods on disk.")
                } else {
                    tnf!(
                        "{count} saved merge is out of date after mod updates.",
                        "{count} saved merges are out of date after mod updates.",
                        count = summary.stale_merges_count
                    )
                },
                t!("Review Patch"),
                Message::Act(Action::OpenPatch),
            ),
            {
                let (tone, detail, cta, msg) = match summary.behind_count {
                    Some(0) => (
                        StepTone::Clear,
                        t!("No merged mod objects sit behind newer vanilla definitions."),
                        t!("Open Behind"),
                        Message::Act(Action::OpenBehind),
                    ),
                    Some(n) => (
                        StepTone::Warn,
                        tnf!(
                            "{count} overridden object was updated by vanilla behind your mods.",
                            "{count} overridden objects were updated by vanilla behind your mods.",
                            count = n
                        ),
                        t!("Sync Objects"),
                        Message::Act(Action::OpenBehind),
                    ),
                    None => (
                        StepTone::Info,
                        if summary.has_scan {
                            t!("Open the Game update tool to check whether vanilla changed beneath merged objects.")
                        } else {
                            t!("Scan conflicts to detect vanilla changes behind active mods.")
                        },
                        if summary.has_scan { t!("Check Changes") } else { t!("Scan Conflicts") },
                        Message::Act(if summary.has_scan { Action::OpenBehind } else { Action::ScanConflicts }),
                    ),
                };
                self.step_card(p, 5, tone, t!("Sync vanilla objects changed behind mods"), detail, cta, msg)
            },
            {
                let (tone, detail, cta, msg) = match summary.script_issues_count {
                    Some(0) => (
                        StepTone::Clear,
                        t!("No unignored removed triggers or effects found in enabled mods."),
                        t!("Open Script Check"),
                        Message::Act(Action::OpenScriptCheck),
                    ),
                    Some(n) => (
                        StepTone::Warn,
                        tnf!(
                            "{count} script issue (removed trigger, effect, or BOM) detected.",
                            "{count} script issues (removed triggers, effects, or BOMs) detected.",
                            count = n
                        ),
                        t!("Inspect Scripts"),
                        Message::Act(Action::OpenScriptCheck),
                    ),
                    None => (
                        StepTone::Info,
                        if summary.has_scan {
                            t!("Run Script Check to catch removed triggers, effects, and UTF-8 BOM files.")
                        } else {
                            t!("Scan conflicts first to validate mod scripts against the installed game.")
                        },
                        if summary.has_scan { t!("Run Script Check") } else { t!("Scan Conflicts") },
                        Message::Act(if summary.has_scan { Action::OpenScriptCheck } else { Action::ScanConflicts }),
                    ),
                };
                self.step_card(p, 6, tone, t!("Fix removed triggers & effects"), detail, cta, msg)
            },
            self.patch_health_card(summary, p),
        ]
        .spacing(10);

        let crash = self.crash_card(p);
        let content = column![hero, steps, crash].spacing(14).max_width(1040);

        container(
            scrollable(container(content).padding([4, 16]).center_x(Fill))
                .direction(scrollable::Direction::Vertical(scrollable::Scrollbar::new().spacing(6)))
                .width(Fill)
                .height(Fill),
        )
        .width(Fill)
        .height(Fill)
        .padding([6, 0])
        .into()
    }

    fn hero_banner<'a>(&'a self, summary: &Summary<'a>, done: usize, p: &'a Palette) -> Element<'a, Message> {
        let title = match &summary.update_versions {
            Some((old, new)) => tf!("Stellaris updated ({old} → {new})", old = old.as_str(), new = new.as_str()),
            None => t!("Mod List & Patch Health"),
        };
        let subtitle = tf!(
            "Collection “{collection}” · {enabled} mods enabled · {game}",
            collection = summary.active_collection,
            enabled = summary.enabled_count,
            game = summary.game_version.unwrap_or("Stellaris")
        );
        let pct = done as f32 / TOTAL_STEPS as f32;
        let fill_w = (360.0 * pct).max(if done > 0 { 12.0 } else { 0.0 });
        let progress = row![
            container(space()).width(fill_w).height(8).style(move |_| surface(p.success, p.success, 4.0)),
            container(space())
                .width(Fill)
                .height(8)
                .style(move |_| surface(p.container_high, p.container_high, 4.0)),
        ]
        .spacing(2)
        .width(360);

        container(
            row![
                column![
                    text(title).font(DISPLAY).size(22),
                    text(subtitle).size(13).color(c(p.muted)),
                    row![
                        progress,
                        text(tf!("{done} of {total} checks clear", done = done, total = TOTAL_STEPS))
                            .size(12)
                            .color(c(if done == TOTAL_STEPS { p.success } else { p.on_window }))
                    ]
                    .spacing(12)
                    .align_y(iced::Center),
                ]
                .spacing(6)
                .width(Fill),
                button(centered(
                    row![
                        icon(icons::COLLECTIONS, 17, p.on_accent),
                        text(t!("Snapshot Collection")).size(14).color(c(p.on_accent))
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                    42.0,
                ))
                .padding([0, 20])
                .on_press(Message::Act(Action::SnapshotCollection))
                .style(move |_, s| pill(p.accent, p.on_accent, s)),
            ]
            .spacing(16)
            .align_y(iced::Center),
        )
        .padding(20)
        .width(Fill)
        .style(move |_| card(p))
        .into()
    }

    #[allow(clippy::too_many_arguments)]
    fn step_card<'a>(
        &self,
        p: &'a Palette,
        number: usize,
        tone: StepTone,
        title: String,
        detail: String,
        cta: String,
        on_press: Message,
    ) -> Element<'a, Message> {
        let (badge_bg, badge_fg, glyph) = match tone {
            StepTone::Clear => (p.container.mix(p.success, 0.22), p.success, "✓"),
            StepTone::Warn => (p.container.mix(p.warning, 0.22), p.warning, "!"),
            StepTone::Error => (p.container.mix(p.error, 0.22), p.error, "×"),
            StepTone::Info => (p.container_high, p.accent, "●"),
        };
        let badge = container(text(format!("{glyph} {number}")).size(12).color(c(badge_fg)))
            .padding([5, 10])
            .style(move |_| surface(badge_bg, badge_fg, 999.0));
        let btn = button(centered(text(cta).size(13), 34.0))
            .padding([0, 14])
            .on_press(on_press)
            .style(move |_, s| pill(p.container_high, p.on_window, s));
        container(
            row![
                badge,
                column![text(title).size(15), text(detail).size(12).color(c(p.muted))].spacing(3).width(Fill),
                btn,
            ]
            .spacing(14)
            .align_y(iced::Center),
        )
        .padding([14, 18])
        .width(Fill)
        .style(move |_| surface(p.container, p.on_window, 18.0))
        .into()
    }

    fn patch_health_card<'a>(&'a self, summary: &Summary<'a>, p: &'a Palette) -> Element<'a, Message> {
        let issues: Vec<(String, String)> = match &self.patch_report {
            Some(Ok(report)) => collect_patch_issues(report),
            _ => Vec::new(),
        };
        let (tone, detail) = if self.patch_checking {
            (StepTone::Info, t!("Validating merged patch braces, duplicates, and prefixes…"))
        } else if !summary.patch_exists {
            (StepTone::Clear, t!("No merged patch folder on disk yet."))
        } else {
            match &self.patch_report {
                Some(Ok(report)) if report.is_ok() && summary.pinned_last => (
                    StepTone::Clear,
                    tf!(
                        "Checked {files} files and {merges} merges: zero brace errors, duplicates, or stale prints; patch is pinned last.",
                        files = report.files_checked,
                        merges = report.merges_checked
                    ),
                ),
                Some(Ok(_)) => (
                    StepTone::Error,
                    tnf!(
                        "{count} structural issue found · {order}",
                        "{count} structural issues found · {order}",
                        count = issues.len(),
                        order = if summary.pinned_last {
                            t!("patch pinned last")
                        } else {
                            t!("patch not pinned last")
                        }
                    ),
                ),
                Some(Err(err)) => (StepTone::Error, tf!("Validation failed: {error}", error = err.as_str())),
                None => (
                    StepTone::Info,
                    if summary.pinned_last {
                        t!("Patch is pinned last. Run Health Check to inspect braces, duplicates, and prefixes.")
                    } else {
                        t!("Patch is not last in load order. Run Health Check to inspect structural integrity.")
                    },
                ),
            }
        };

        let (badge_bg, badge_fg, glyph) = match tone {
            StepTone::Clear => (p.container.mix(p.success, 0.22), p.success, "✓"),
            StepTone::Warn => (p.container.mix(p.warning, 0.22), p.warning, "!"),
            StepTone::Error => (p.container.mix(p.error, 0.22), p.error, "×"),
            StepTone::Info => (p.container_high, p.accent, "●"),
        };
        let badge = container(text(format!("{glyph} 7")).size(12).color(c(badge_fg)))
            .padding([5, 10])
            .style(move |_| surface(badge_bg, badge_fg, 999.0));

        let mut actions_row = row![].spacing(8).align_y(iced::Center);
        if !issues.is_empty() {
            actions_row = actions_row.push(
                button(centered(
                    text(if self.patch_details_open { t!("Hide details ▴") } else { t!("Details ▾") }).size(13),
                    34.0,
                ))
                .padding([0, 12])
                .on_press(Message::TogglePatchDetails)
                .style(move |_, s| ghost(p.on_window, s)),
            );
        }
        actions_row = actions_row.push(
            button(centered(
                text(if self.patch_checking { t!("Checking…") } else { t!("Run Health Check") }).size(13),
                34.0,
            ))
            .padding([0, 14])
            .on_press_maybe((!self.patch_checking).then_some(Message::RunPatchCheck))
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
        );

        let mut card_col = column![
            row![
                badge,
                column![
                    row![
                        text(t!("Verify Patch Health")).size(15),
                        if summary.patch_exists && !summary.pinned_last {
                            filled_chip(t!("Not pinned last"), p.warning, p.on_accent)
                        } else {
                            space().width(0).into()
                        },
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                    text(detail).size(12).color(c(p.muted)),
                ]
                .spacing(3)
                .width(Fill),
                actions_row,
            ]
            .spacing(14)
            .align_y(iced::Center),
        ]
        .spacing(10);

        if self.patch_details_open && !issues.is_empty() {
            let mut list = column![].spacing(4);
            for (kind, item) in issues.iter().take(24) {
                list = list.push(
                    container(
                        row![chip(kind.clone(), p.error), text(item.clone()).font(MONO).size(11).width(Fill),]
                            .spacing(8)
                            .align_y(iced::Center),
                    )
                    .padding([6, 10])
                    .width(Fill)
                    .style(move |_| surface(p.container_high, p.on_window, 10.0)),
                );
            }
            card_col = card_col.push(list);
        }

        container(card_col)
            .padding([14, 18])
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 18.0))
            .into()
    }

    fn crash_card<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let refresh_btn = button(centered(
            row![
                icon(icons::REFRESH, 14, p.on_window),
                text(if self.crash_loading { t!("Reading…") } else { t!("Refresh") }).size(12)
            ]
            .spacing(6)
            .align_y(iced::Center),
            30.0,
        ))
        .padding([0, 12])
        .on_press_maybe((!self.crash_loading).then_some(Message::RefreshCrash))
        .style(move |_, s| ghost(p.on_window, s));

        let Some(report) = &self.latest_crash else {
            return container(
                row![
                    icon(icons::OK, 18, p.success),
                    column![
                        text(t!("No recent Stellaris crash dumps found")).size(15),
                        text(t!("Recent crashes in Documents/Paradox Interactive/Stellaris/crashes will be analyzed here."))
                            .size(12)
                            .color(c(p.muted)),
                    ]
                    .spacing(3)
                    .width(Fill),
                    refresh_btn,
                ]
                .spacing(14)
                .align_y(iced::Center),
            )
            .padding([16, 18])
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 18.0))
            .into();
        };

        let crash_name = report.crash_dir.file_name().and_then(|n| n.to_str()).unwrap_or("stellaris").to_owned();
        let duration = report
            .session_length_seconds
            .map(format_duration)
            .or_else(|| report.session_length_raw.clone())
            .unwrap_or_else(|| "—".to_owned());
        let when = report.meta_date.clone().unwrap_or_else(|| "—".to_owned());
        let exc = report.exception.clone().unwrap_or_else(|| t!("Unknown exception"));
        let sig = report.stack_signature.clone().unwrap_or_else(|| "—".to_owned());
        let patch_cites: Vec<&str> = report.using_patch_files.iter().filter(|f| f.is_patch_file).map(|f| f.file.as_str()).collect();
        let diff_count = report.only_in_meta_yml.len() + report.only_in_dlc_load.len();

        let stat = |label: String, value: String, tone: Rgb| {
            container(column![text(label).size(11).color(c(p.muted)), text(value).font(MONO).size(12).color(c(tone)),].spacing(2))
                .padding([8, 12])
                .width(Fill)
                .style(move |_| surface(p.container_high, p.on_window, 12.0))
        };

        let mut col = column![
            row![
                icon(icons::WARNING, 18, p.error),
                column![
                    text(t!("Latest Crash Diagnostics")).size(16),
                    text(tf!("{name} · {when}", name = crash_name.as_str(), when = when.as_str()))
                        .font(MONO)
                        .size(11)
                        .color(c(p.muted)),
                ]
                .spacing(2)
                .width(Fill),
                refresh_btn,
                button(centered(text(t!("Inspect Logs")).size(13), 34.0))
                    .padding([0, 14])
                    .on_press(Message::Act(Action::OpenLogs))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                button(centered(text(t!("Find Crashing Mod")).size(13).color(c(p.on_accent)), 34.0))
                    .padding([0, 14])
                    .on_press(Message::Act(Action::OpenCrashHunt))
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
            ]
            .spacing(10)
            .align_y(iced::Center),
            row![
                stat(t!("Session length"), duration, p.on_window),
                stat(t!("Exception"), exc, p.error),
                stat(t!("Stack signature"), sig, p.on_window),
                stat(
                    t!("Patch files in log"),
                    if patch_cites.is_empty() {
                        t!("None")
                    } else {
                        tnf!("{count} file", "{count} files", count = patch_cites.len())
                    },
                    if patch_cites.is_empty() { p.on_window } else { p.warning }
                ),
            ]
            .spacing(8),
        ]
        .spacing(10);

        if !patch_cites.is_empty() {
            let preview = patch_cites.iter().take(4).copied().collect::<Vec<_>>().join(", ");
            col = col.push(
                container(
                    text(tf!("error.log loaded merged patch files: {files}", files = preview))
                        .font(MONO)
                        .size(11)
                        .color(c(p.warning)),
                )
                .padding([8, 12])
                .width(Fill)
                .style(move |_| surface(p.container.mix(p.warning, 0.14), p.warning, 10.0)),
            );
        }
        if diff_count > 0 {
            col = col.push(
                text(tnf!(
                    "{count} mod difference between crash meta.yml and current dlc_load.json.",
                    "{count} mod differences between crash meta.yml and current dlc_load.json.",
                    count = diff_count
                ))
                .size(12)
                .color(c(p.muted)),
            );
        }

        container(col)
            .padding(18)
            .width(Fill)
            .style(move |_| iced::widget::container::Style {
                border: Border {
                    radius: 20.0.into(),
                    width: 1.0,
                    color: alpha(p.error, 0.35),
                },
                ..surface(p.container, p.on_window, 20.0)
            })
            .into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepTone {
    Clear,
    Warn,
    Error,
    Info,
}

fn load_crash_task(user_dir: PathBuf) -> Task<Message> {
    Task::perform(
        async move { tokio::task::spawn_blocking(move || crash::latest_crash(&user_dir)).await.ok().flatten() },
        Message::CrashLoaded,
    )
}

fn validate_patch_task(root: PathBuf, roots: std::collections::HashMap<String, PathBuf>) -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || patch::validate_dir(&root, Some(&roots)).map_err(|e| e.to_string()))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
        },
        Message::PatchChecked,
    )
}

pub(crate) fn completed_steps(state: &State, summary: &Summary<'_>) -> usize {
    let mut done = 0;
    if state.snapshotted {
        done += 1;
    }
    if summary.outdated_count == 0 {
        done += 1;
    }
    if summary.workshop_updates_count == 0 {
        done += 1;
    }
    if summary.stale_merges_count == 0 {
        done += 1;
    }
    if summary.behind_count == Some(0) {
        done += 1;
    }
    if summary.script_issues_count == Some(0) {
        done += 1;
    }
    if !summary.patch_exists || (summary.pinned_last && matches!(&state.patch_report, Some(Ok(r)) if r.is_ok())) {
        done += 1;
    }
    done
}

pub(crate) fn collect_patch_issues(report: &PatchReport) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for item in &report.brace_errors {
        out.push((t!("Braces"), item.clone()));
    }
    for item in &report.cross_file_duplicates {
        out.push((t!("Duplicate key"), item.clone()));
    }
    for item in &report.misplaced_prefixes {
        out.push((t!("Load order prefix"), item.clone()));
    }
    for item in &report.redundant_merges {
        out.push((t!("Redundant merge"), item.clone()));
    }
    for item in &report.stale_prints {
        out.push((t!("Stale source"), item.clone()));
    }
    out
}

pub(crate) fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        tf!("{hours}h {mins}m", hours = h, mins = m)
    } else if m > 0 {
        tf!("{mins}m {secs}s", mins = m, secs = s)
    } else {
        tf!("{secs}s", secs = s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_summary() -> Summary<'static> {
        Summary {
            game_version: Some("4.0.2"),
            update_versions: None,
            enabled_count: 100,
            outdated_count: 0,
            workshop_updates_count: 0,
            stale_merges_count: 0,
            behind_count: Some(0),
            script_issues_count: Some(0),
            has_scan: true,
            active_collection: "Default",
            pinned_last: true,
            patch_exists: false,
        }
    }

    #[test]
    fn completed_steps_counts_clear_checks_and_snapshot() {
        let mut state = State::new();
        let mut summary = clean_summary();
        assert_eq!(completed_steps(&state, &summary), 6);

        state.mark_snapshotted();
        assert_eq!(completed_steps(&state, &summary), 7);

        summary.patch_exists = true;
        // Patch exists but health check hasn't run yet -> step 7 incomplete
        assert_eq!(completed_steps(&state, &summary), 6);

        state.patch_report = Some(Ok(PatchReport::default()));
        assert_eq!(completed_steps(&state, &summary), 7);
    }

    #[test]
    fn format_duration_renders_human_units() {
        assert_eq!(format_duration(42.3), "42s");
        assert_eq!(format_duration(198.0), "3m 18s");
        assert_eq!(format_duration(4320.0), "1h 12m");
    }
}
