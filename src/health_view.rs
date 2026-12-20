//! Post-Update Checklist, Patch Health verification (`validate_dir`), and
//! latest crash dump diagnostics shown on the dedicated top-level Health tab.

use std::path::PathBuf;

use drukhal_core::merge::patch::{self, FindingKind, PatchFinding, PatchReport, StaleReason, ValidationContext};
use drukhal_core::paradox::crash::{self, CrashReport};
use iced::widget::{button, column, container, row, scrollable, space, text};
use iced::{Border, Element, Fill, Task};

use crate::library::Library;
use crate::palette::{Palette, Rgb};
use crate::style::{MONO, alpha, c, card, centered, chip, filled_chip, filter_chip, ghost, icon, icons, pill, surface};

const TOTAL_STEPS: usize = 7;
const INITIAL_FINDING_LIMIT: usize = 24;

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
    pub impact_findings_count: Option<usize>,
    pub has_scan: bool,
    pub active_collection: &'a str,
    pub pinned_last: bool,
    pub patch_exists: bool,
    pub vanilla_fios: Vec<&'a drukhal_core::merge::vanilla_fios::VanillaWinsFios>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    SnapshotCollection,
    OpenOutdatedMods,
    OpenUpdates,
    OpenPatch,
    OpenPatchOutdated,
    OpenPatchFinding { object: Option<(String, String)>, file: String },
    OpenPatchFile(String),
    OpenPatchFolder,
    PinPatchLast,
    FixPatchPrefixes,
    PruneRedundant(Vec<(Option<(String, String)>, String)>),
    RemovePatchFinding { object: Option<(String, String)>, file: String },
    UndoPatchChange,
    OpenBehind,
    OpenScriptCheck,
    OpenLogs,
    OpenCrashHunt,
    OpenVanillaFios,
    ScanConflicts,
}

#[derive(Debug, Clone)]
pub enum Message {
    RunPatchCheck,
    PatchChecked(u64, Result<PatchReport, String>),
    TogglePatchDetails,
    FilterPatchFindings(Option<FindingKind>),
    ShowAllPatchFindings,
    TogglePatchOverrides,
    ToggleVanillaFios,
    RefreshCrash,
    CrashLoaded(Option<CrashReport>),
    Act(Action),
}

pub struct State {
    patch_checking: bool,
    patch_run: u64,
    patch_report: Option<Result<PatchReport, String>>,
    patch_details_open: bool,
    patch_show_all: bool,
    patch_kind_filter: Option<FindingKind>,
    patch_overrides_open: bool,
    vanilla_fios_open: bool,
    patch_undo_available: bool,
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
            patch_run: 0,
            patch_report: None,
            patch_details_open: false,
            patch_show_all: false,
            patch_kind_filter: None,
            patch_overrides_open: false,
            vanilla_fios_open: false,
            patch_undo_available: false,
            crash_loading: false,
            latest_crash: None,
            snapshotted: false,
        }
    }

    pub fn mark_snapshotted(&mut self) {
        self.snapshotted = true;
    }

    pub fn set_patch_undo_available(&mut self, available: bool) {
        self.patch_undo_available = available;
    }

    pub fn run_patch_check(&mut self, library: &mut Library) -> Task<Message> {
        let root = library.patch_target().root(&library.user_dir);
        if !root.is_dir() {
            self.patch_checking = false;
            self.patch_report = None;
            return Task::none();
        }
        self.patch_run = self.patch_run.wrapping_add(1);
        self.patch_checking = true;
        let ctx = library.validation_context();
        validate_patch_task(self.patch_run, root, ctx)
    }

    pub fn refresh(&mut self, library: &mut Library) -> Task<Message> {
        let mut tasks = Vec::new();
        if !self.crash_loading {
            self.crash_loading = true;
            tasks.push(load_crash_task(library.user_dir.clone()));
        }
        if !self.patch_checking {
            tasks.push(self.run_patch_check(library));
        }
        Task::batch(tasks)
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Option<Action>) {
        match message {
            Message::RunPatchCheck => {
                if self.patch_checking {
                    return (Task::none(), None);
                }
                (self.run_patch_check(library), None)
            }
            Message::PatchChecked(run, result) => {
                if run != self.patch_run {
                    return (Task::none(), None);
                }
                self.patch_checking = false;
                self.patch_show_all = false;
                if let Ok(report) = &result {
                    if let Some(kind) = self.patch_kind_filter
                        && !report.findings.iter().any(|f| f.kind == kind && f.kind != FindingKind::SingleSourceOverride)
                    {
                        self.patch_kind_filter = None;
                    }
                } else {
                    self.patch_kind_filter = None;
                }
                self.patch_report = Some(result);
                (Task::none(), None)
            }
            Message::TogglePatchDetails => {
                self.patch_details_open = !self.patch_details_open;
                (Task::none(), None)
            }
            Message::FilterPatchFindings(kind) => {
                self.patch_kind_filter = if self.patch_kind_filter == kind { None } else { kind };
                self.patch_show_all = false;
                (Task::none(), None)
            }
            Message::ShowAllPatchFindings => {
                self.patch_show_all = true;
                (Task::none(), None)
            }
            Message::TogglePatchOverrides => {
                self.patch_overrides_open = !self.patch_overrides_open;
                (Task::none(), None)
            }
            Message::ToggleVanillaFios => {
                self.vanilla_fios_open = !self.vanilla_fios_open;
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
                        t!("Review Game Changes"),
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
                let (tone, mut detail, cta, msg) = match summary.script_issues_count {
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
                if let Some(impact) = summary.impact_findings_count
                    && impact > 0
                {
                    detail.push_str("  ");
                    detail.push_str(&tnf!("{count} override impact finding.", "{count} override impact findings.", count = impact));
                }
                self.step_card(p, 6, tone, t!("Fix removed triggers & effects"), detail, cta, msg)
            },
            self.patch_health_card(summary, p),
        ]
        .spacing(10);

        let crash = self.crash_card(p);
        let vanilla_fios = self.vanilla_fios_card(summary, p);
        let content = column![hero, steps, vanilla_fios, crash].spacing(14).max_width(1040);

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

        let status_badge: Element<'a, Message> = if done == TOTAL_STEPS {
            filled_chip(t!("All checks clear"), p.container.mix(p.success, 0.22), p.success)
        } else {
            let remaining = TOTAL_STEPS.saturating_sub(done);
            filled_chip(
                tnf!("{count} item needs review", "{count} items need review", count = remaining),
                p.container.mix(p.warning, 0.22),
                p.warning,
            )
        };
        container(
            row![
                column![
                    text(title).size(20),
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
                status_badge,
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

    fn vanilla_fios_card<'a>(&'a self, summary: &Summary<'a>, p: &'a Palette) -> Element<'a, Message> {
        if summary.vanilla_fios.is_empty() {
            return space().height(0).into();
        }
        let count = summary.vanilla_fios.len();
        let mut col = column![
            row![
                container(text(tf!("! {count}", count = count)).size(12).color(c(p.warning)))
                    .padding([5, 10])
                    .style(move |_| surface(p.container.mix(p.warning, 0.22), p.warning, 999.0)),
                column![
                    row![text(t!("Vanilla overrides mod (first-file rule)")).size(15), chip("FIOS", p.muted),]
                        .spacing(8)
                        .align_y(iced::Center),
                    text(tnf!(
                        "{count} mod object sorts after vanilla in a first-file-wins folder, so vanilla silently wins.",
                        "{count} mod objects sort after vanilla in first-file-wins folders, so vanilla silently wins.",
                        count = count
                    ))
                    .size(12)
                    .color(c(p.muted)),
                ]
                .spacing(3)
                .width(Fill),
                button(centered(text(t!("Inspect & Fix")).size(13).color(c(p.on_accent)), 34.0))
                    .padding([0, 14])
                    .on_press(Message::Act(Action::OpenVanillaFios))
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
                button(centered(text(if self.vanilla_fios_open { t!("Hide ▴") } else { t!("Show ▾") }).size(13), 34.0))
                    .padding([0, 12])
                    .on_press(Message::ToggleVanillaFios)
                    .style(move |_, s| ghost(p.on_window, s)),
            ]
            .spacing(14)
            .align_y(iced::Center),
        ]
        .spacing(8);

        if self.vanilla_fios_open {
            let mut list = column![].spacing(4);
            for item in summary.vanilla_fios.iter().take(INITIAL_FINDING_LIMIT) {
                list = list.push(
                    container(
                        column![
                            text(format!("{}/{}", item.category, item.key)).font(MONO).size(12),
                            row![
                                filled_chip(t!("Loses"), p.container.mix(p.warning, 0.22), p.warning),
                                text(item.mod_name.as_str()).size(12).color(c(p.on_window)),
                                text(item.mod_file.as_str()).font(MONO).size(11).color(c(p.muted)),
                                filled_chip(t!("Wins"), p.container_high, p.muted),
                                text(t!("Vanilla")).size(12).color(c(p.on_window)),
                                text(item.vanilla_file.as_str()).font(MONO).size(11).color(c(p.muted)),
                            ]
                            .spacing(8)
                            .align_y(iced::Center)
                            .wrap(),
                        ]
                        .spacing(6),
                    )
                    .padding([8, 12])
                    .width(Fill)
                    .style(move |_| surface(p.container_high, p.on_window, 10.0)),
                );
            }
            if summary.vanilla_fios.len() > INITIAL_FINDING_LIMIT {
                list = list.push(
                    text(tnf!(
                        "{count} more omitted",
                        "{count} more omitted",
                        count = summary.vanilla_fios.len() - INITIAL_FINDING_LIMIT
                    ))
                    .size(12)
                    .color(c(p.muted)),
                );
            }
            col = col.push(list);
        }

        container(col)
            .padding([14, 18])
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 18.0))
            .into()
    }

    fn patch_health_card<'a>(&'a self, summary: &Summary<'a>, p: &'a Palette) -> Element<'a, Message> {
        let report_ok = self.patch_report.as_ref().and_then(|r| r.as_ref().ok());
        let actionable: Vec<&PatchFinding> = report_ok
            .map(|r| r.findings.iter().filter(|f| f.kind != FindingKind::SingleSourceOverride).collect())
            .unwrap_or_default();
        let overrides: Vec<&PatchFinding> = report_ok
            .map(|r| r.findings.iter().filter(|f| f.kind == FindingKind::SingleSourceOverride).collect())
            .unwrap_or_default();
        let prunable = report_ok.map(PatchReport::prunable_redundant_entries).unwrap_or_default();
        let structural_count = report_ok.map_or(0, PatchReport::structural_error_count);
        let redundant_count = report_ok.map_or(0, |r| r.redundant_merges.len());
        let overrides_count = overrides.len();

        let (tone, detail) = if self.patch_checking {
            (StepTone::Info, t!("Validating merged patch braces, duplicates, and prefixes…"))
        } else if !summary.patch_exists {
            (StepTone::Clear, t!("No merged patch folder on disk yet."))
        } else {
            match &self.patch_report {
                Some(Ok(report)) if structural_count > 0 => {
                    let mut parts = vec![tnf!(
                        "{count} structural issue found",
                        "{count} structural issues found",
                        count = structural_count
                    )];
                    if redundant_count > 0 {
                        parts.push(tnf!("{count} redundant merge", "{count} redundant merges", count = redundant_count));
                    }
                    if overrides_count > 0 {
                        parts.push(tnf!("{count} single-mod override", "{count} single-mod overrides", count = overrides_count));
                    }
                    parts.push(if summary.pinned_last {
                        t!("patch pinned last")
                    } else {
                        t!("patch not pinned last")
                    });
                    (StepTone::Error, parts.join(" · "))
                }
                Some(Ok(_)) if !summary.pinned_last => {
                    let mut parts = vec![t!("No structural errors, but the patch is not pinned last in load order")];
                    if redundant_count > 0 {
                        parts.push(tnf!(
                            "{count} redundant merge can be pruned",
                            "{count} redundant merges can be pruned",
                            count = redundant_count
                        ));
                    }
                    if overrides_count > 0 {
                        parts.push(tnf!(
                            "{count} single-mod override kept",
                            "{count} single-mod overrides kept",
                            count = overrides_count
                        ));
                    }
                    (StepTone::Warn, parts.join(" · "))
                }
                Some(Ok(_)) if redundant_count > 0 => {
                    let mut parts = vec![tnf!(
                        "{count} merge already wins without the patch and can be pruned",
                        "{count} merges already win without the patch and can be pruned",
                        count = redundant_count
                    )];
                    if overrides_count > 0 {
                        parts.push(tnf!(
                            "{count} single-mod override kept to win load order",
                            "{count} single-mod overrides kept to win load order",
                            count = overrides_count
                        ));
                    }
                    (StepTone::Warn, parts.join(" · "))
                }
                Some(Ok(report)) => (
                    StepTone::Clear,
                    if overrides_count == 0 {
                        tf!(
                            "Checked {files} files and {merges} merges: zero errors, duplicates, or stale prints; patch is pinned last.",
                            files = report.files_checked,
                            merges = report.merges_checked
                        )
                    } else {
                        tnf!(
                            "Checked {files} files and {merges} merges: patch healthy and pinned last · {count} single-mod override kept for load order.",
                            "Checked {files} files and {merges} merges: patch healthy and pinned last · {count} single-mod overrides kept for load order.",
                            count = overrides_count,
                            files = report.files_checked,
                            merges = report.merges_checked
                        )
                    },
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
        if summary.patch_exists {
            if !summary.pinned_last {
                actions_row = actions_row.push(
                    button(centered(text(t!("Pin Patch Last")).size(13).color(c(p.on_accent)), 34.0))
                        .padding([0, 14])
                        .on_press(Message::Act(Action::PinPatchLast))
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                );
            } else if report_ok.is_some_and(|r| !r.misplaced_prefixes.is_empty()) {
                actions_row = actions_row.push(
                    button(centered(text(t!("Fix Prefixes")).size(13).color(c(p.on_accent)), 34.0))
                        .padding([0, 14])
                        .on_press(Message::Act(Action::FixPatchPrefixes))
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                );
            } else if structural_count == 0 && !prunable.is_empty() {
                let count = prunable.len();
                actions_row = actions_row.push(
                    button(centered(
                        text(tf!("Prune Redundant ({count})", count = count)).size(13).color(c(p.on_accent)),
                        34.0,
                    ))
                    .padding([0, 14])
                    .on_press(Message::Act(Action::PruneRedundant(prunable.clone())))
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
                );
            } else if report_ok.is_some_and(|r| !r.stale_prints.is_empty()) {
                actions_row = actions_row.push(
                    button(centered(text(t!("Review Stale Merges")).size(13), 34.0))
                        .padding([0, 14])
                        .on_press(Message::Act(Action::OpenPatchOutdated))
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                );
            } else {
                actions_row = actions_row.push(
                    button(centered(text(t!("Review Patch")).size(13), 34.0))
                        .padding([0, 14])
                        .on_press(Message::Act(Action::OpenPatch))
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                );
            }
        }
        if self.patch_undo_available {
            actions_row = actions_row.push(
                button(centered(text(t!("Undo")).size(13), 34.0))
                    .padding([0, 12])
                    .on_press(Message::Act(Action::UndoPatchChange))
                    .style(move |_, s| ghost(p.on_window, s)),
            );
        }
        if !actionable.is_empty() {
            actions_row = actions_row.push(
                button(centered(
                    text(if self.patch_details_open { t!("Hide details ▴") } else { t!("Details ▾") }).size(13),
                    34.0,
                ))
                .padding([0, 12])
                .on_press(Message::TogglePatchDetails)
                .style(move |_, s| ghost(p.on_window, s)),
            );
        } else if !overrides.is_empty() {
            let label = if self.patch_details_open {
                t!("Hide overrides ▴")
            } else {
                tf!("Overrides ({count}) ▾", count = overrides.len())
            };
            actions_row = actions_row.push(
                button(centered(text(label).size(13), 34.0))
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
                            filled_chip(t!("Not pinned last"), p.warning, p.on_warning)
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

        if self.patch_details_open && (!actionable.is_empty() || !overrides.is_empty()) {
            let mut details = column![].spacing(8);

            if !actionable.is_empty() {
                if let Some(report) = report_ok {
                    details = details.push(self.patch_bulk_actions(summary, report, &prunable, p));
                }
                if let Some(filter_bar) = self.patch_filter_chips(&actionable, p) {
                    details = details.push(filter_bar);
                }
                let filtered: Vec<&PatchFinding> = actionable
                    .iter()
                    .copied()
                    .filter(|f| self.patch_kind_filter.is_none_or(|k| f.kind == k))
                    .collect();
                details = details.push(self.finding_list(&filtered, p));

                if !overrides.is_empty() {
                    let count = overrides.len();
                    let arrow = if self.patch_overrides_open { "▾" } else { "▸" };
                    let ov_label = format!(
                        "{} {arrow}",
                        tnf!(
                            "{count} single-mod override kept to win load order",
                            "{count} single-mod overrides kept to win load order",
                            count = count
                        )
                    );
                    details = details.push(
                        button(text(ov_label).size(12).color(c(p.muted)))
                            .padding([4, 8])
                            .on_press(Message::TogglePatchOverrides)
                            .style(move |_, s| ghost(p.muted, s)),
                    );
                    if self.patch_overrides_open {
                        details = details.push(self.finding_list(&overrides, p));
                    }
                }
            } else if !overrides.is_empty() {
                details = details.push(
                    text(t!(
                        "These single-mod copies are kept so the chosen mod beats another mod in load order. No action is needed."
                    ))
                    .size(12)
                    .color(c(p.muted)),
                );
                details = details.push(self.finding_list(&overrides, p));
            }

            card_col = card_col.push(details);
        }

        container(card_col)
            .padding([14, 18])
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 18.0))
            .into()
    }

    fn patch_bulk_actions<'a>(
        &self,
        summary: &Summary<'a>,
        report: &PatchReport,
        prunable: &[(Option<(String, String)>, String)],
        p: &'a Palette,
    ) -> Element<'a, Message> {
        let mut strip = row![].spacing(8).align_y(iced::Center);
        if summary.patch_exists && !summary.pinned_last {
            strip = strip.push(
                button(text(t!("Pin Patch Last")).size(12).color(c(p.on_accent)))
                    .padding([5, 11])
                    .on_press(Message::Act(Action::PinPatchLast))
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
            );
        }
        if !report.misplaced_prefixes.is_empty() {
            strip = strip.push(
                button(text(tf!("Fix Prefixes ({count})", count = report.misplaced_prefixes.len())).size(12))
                    .padding([5, 11])
                    .on_press(Message::Act(Action::FixPatchPrefixes))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
            );
        }
        if !report.stale_prints.is_empty() {
            strip = strip.push(
                button(text(tf!("Review Stale Merges ({count})", count = report.stale_prints.len())).size(12))
                    .padding([5, 11])
                    .on_press(Message::Act(Action::OpenPatchOutdated))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
            );
        }
        if !prunable.is_empty() {
            strip = strip.push(
                button(text(tf!("Prune Redundant ({count})", count = prunable.len())).size(12))
                    .padding([5, 11])
                    .on_press(Message::Act(Action::PruneRedundant(prunable.to_vec())))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
            );
        }
        strip = strip.push(
            button(text(t!("Review Patch")).size(12))
                .padding([5, 11])
                .on_press(Message::Act(Action::OpenPatch))
                .style(move |_, s| ghost(p.on_window, s)),
        );
        strip = strip.push(
            button(text(t!("Open Patch Folder")).size(12))
                .padding([5, 11])
                .on_press(Message::Act(Action::OpenPatchFolder))
                .style(move |_, s| ghost(p.on_window, s)),
        );
        strip.wrap().into()
    }

    fn patch_filter_chips<'a>(&self, actionable: &[&PatchFinding], p: &'a Palette) -> Option<Element<'a, Message>> {
        let kinds = [
            FindingKind::BraceError,
            FindingKind::CrossFileDuplicate,
            FindingKind::MisplacedPrefix,
            FindingKind::StaleSource,
            FindingKind::RedundantMerge,
        ];
        let counts: Vec<(FindingKind, usize)> = kinds
            .into_iter()
            .filter_map(|k| {
                let c = actionable.iter().filter(|f| f.kind == k).count();
                (c > 0).then_some((k, c))
            })
            .collect();
        if counts.len() <= 1 {
            return None;
        }
        let all_active = self.patch_kind_filter.is_none();
        let mut chips = row![
            button(
                text(tf!("All ({count})", count = actionable.len()))
                    .size(11)
                    .color(c(if all_active { p.on_window } else { p.muted }))
            )
            .padding([3, 10])
            .on_press(Message::FilterPatchFindings(None))
            .style(move |_, s| filter_chip(p, all_active, s)),
        ]
        .spacing(6)
        .align_y(iced::Center);
        for (kind, count) in counts {
            let active = self.patch_kind_filter == Some(kind);
            let label = format!("{} ({})", finding_kind_label(kind), count);
            chips = chips.push(
                button(text(label).size(11).color(c(if active { p.on_window } else { p.muted })))
                    .padding([3, 10])
                    .on_press(Message::FilterPatchFindings(Some(kind)))
                    .style(move |_, s| filter_chip(p, active, s)),
            );
        }
        Some(chips.wrap().into())
    }

    fn finding_list<'a>(&self, findings: &[&PatchFinding], p: &'a Palette) -> Element<'a, Message> {
        let limit = if self.patch_show_all { findings.len() } else { INITIAL_FINDING_LIMIT };
        let mut list = column![].spacing(4);
        for f in findings.iter().copied().take(limit) {
            list = list.push(self.finding_row(f, p));
        }
        if findings.len() > limit {
            let hidden = findings.len() - limit;
            list = list.push(
                button(
                    text(tf!("Show all ({total}) · {hidden} more", total = findings.len(), hidden = hidden))
                        .size(12)
                        .color(c(p.accent)),
                )
                .padding([6, 10])
                .on_press(Message::ShowAllPatchFindings)
                .style(move |_, s| ghost(p.accent, s)),
            );
        }
        list.into()
    }

    fn finding_row<'a>(&self, f: &PatchFinding, p: &'a Palette) -> Element<'a, Message> {
        let (badge_label, badge_color, headline, explanation) = format_finding(f, p);
        let mut row_actions = row![].spacing(4).align_y(iced::Center);

        if f.tracked {
            row_actions = row_actions.push(
                button(text(t!("Open")).size(11))
                    .padding([4, 8])
                    .on_press(Message::Act(Action::OpenPatchFinding {
                        object: f.object.clone(),
                        file: f.file.clone(),
                    }))
                    .style(move |_, s| ghost(p.on_window, s)),
            );
        } else if f.kind == FindingKind::CrossFileDuplicate {
            row_actions = row_actions.push(
                button(text(t!("Open Folder")).size(11))
                    .padding([4, 8])
                    .on_press(Message::Act(Action::OpenPatchFolder))
                    .style(move |_, s| ghost(p.on_window, s)),
            );
        } else {
            row_actions = row_actions.push(
                button(text(t!("Open File")).size(11))
                    .padding([4, 8])
                    .on_press(Message::Act(Action::OpenPatchFile(f.file.clone())))
                    .style(move |_, s| ghost(p.on_window, s)),
            );
        }

        if f.tracked && f.kind == FindingKind::CrossFileDuplicate {
            row_actions = row_actions.push(
                button(text(t!("Open Folder")).size(11))
                    .padding([4, 8])
                    .on_press(Message::Act(Action::OpenPatchFolder))
                    .style(move |_, s| ghost(p.on_window, s)),
            );
        }

        if f.tracked && matches!(f.kind, FindingKind::BraceError | FindingKind::StaleSource | FindingKind::RedundantMerge) {
            row_actions = row_actions.push(
                button(text(t!("Remove")).size(11).color(c(p.error)))
                    .padding([4, 8])
                    .on_press(Message::Act(Action::RemovePatchFinding {
                        object: f.object.clone(),
                        file: f.file.clone(),
                    }))
                    .style(move |_, s| ghost(p.error, s)),
            );
        }

        container(
            row![
                chip(badge_label, badge_color),
                column![
                    text(headline).font(MONO).size(11).wrapping(text::Wrapping::WordOrGlyph),
                    text(explanation).size(11).color(c(p.muted)).wrapping(text::Wrapping::WordOrGlyph),
                ]
                .spacing(2)
                .width(Fill),
                row_actions,
            ]
            .spacing(10)
            .align_y(iced::Center),
        )
        .padding([7, 10])
        .width(Fill)
        .style(move |_| surface(p.container_high, p.on_window, 10.0))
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

fn validate_patch_task(run: u64, root: PathBuf, ctx: ValidationContext) -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || patch::validate_dir_with_context(&root, &ctx).map_err(|e| e.to_string()))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
        },
        move |res| Message::PatchChecked(run, res),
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
    if !summary.patch_exists
        || (summary.pinned_last && matches!(&state.patch_report, Some(Ok(r)) if !r.has_structural_errors() && r.redundant_merges.is_empty()))
    {
        done += 1;
    }
    done
}

fn finding_kind_label(kind: FindingKind) -> String {
    match kind {
        FindingKind::BraceError => t!("Braces"),
        FindingKind::CrossFileDuplicate => t!("Duplicate key"),
        FindingKind::MisplacedPrefix => t!("Load order prefix"),
        FindingKind::StaleSource => t!("Stale source"),
        FindingKind::RedundantMerge => t!("Redundant merge"),
        FindingKind::SingleSourceOverride => t!("Override"),
    }
}

fn format_finding(f: &PatchFinding, p: &Palette) -> (String, Rgb, String, String) {
    let object_or_file = || match &f.object {
        Some((cat, key)) => format!("{cat}/{key}"),
        None => f.file.clone(),
    };
    let label = finding_kind_label(f.kind);
    match f.kind {
        FindingKind::BraceError => {
            let headline = match &f.object {
                Some((cat, key)) => format!("{cat}/{key} · {}", f.file),
                None => f.file.clone(),
            };
            (label, p.error, headline, f.detail.clone())
        }
        FindingKind::CrossFileDuplicate => (
            label,
            p.error,
            object_or_file(),
            tf!("Defined in multiple patch files: {files}", files = f.related_files.join(", ")),
        ),
        FindingKind::MisplacedPrefix => {
            let headline = match &f.object {
                Some((cat, key)) => format!("{} ({cat}/{key})", f.file),
                None => f.file.clone(),
            };
            let explanation = tf!(
                "Filename prefix won't sort properly in {category} (expected {prefix}).",
                category = f.detail.as_str(),
                prefix = f.expected_prefix.as_deref().unwrap_or("")
            );
            (label, p.error, headline, explanation)
        }
        FindingKind::StaleSource => {
            let mod_name = f.source_mod.as_deref().unwrap_or("");
            let src_file = f.source_file.as_deref().unwrap_or("");
            let explanation = match f.stale_reason {
                Some(StaleReason::Untracked) => t!("Saved before source tracking; open in Patch to keep or re-merge."),
                Some(StaleReason::SourceUnavailable) => tf!(
                    "Source mod “{mod_name}” ({id}) is disabled or not installed.",
                    mod_name = mod_name,
                    id = f.detail.as_str()
                ),
                Some(StaleReason::DefinitionRemoved) => tf!(
                    "“{mod_name}” no longer defines {key} in {source_file}.",
                    mod_name = mod_name,
                    key = f.detail.as_str(),
                    source_file = src_file
                ),
                Some(StaleReason::FileRemoved) => tf!("“{mod_name}” no longer ships {source_file}.", mod_name = mod_name, source_file = src_file),
                Some(StaleReason::Drifted) | None => tf!(
                    "“{mod_name}” ({source_file}) changed since this merge was saved.",
                    mod_name = mod_name,
                    source_file = src_file
                ),
            };
            (label, p.warning, object_or_file(), explanation)
        }
        FindingKind::RedundantMerge => {
            let mod_name = f.source_mod.as_deref().unwrap_or("");
            let src_file = f.source_file.as_deref().unwrap_or("");
            let explanation = if f.safe_to_prune {
                tf!(
                    "Matches “{mod_name}” ({source_file}), which already wins load order without this patch entry.",
                    mod_name = mod_name,
                    source_file = src_file
                )
            } else {
                tf!(
                    "Matches “{mod_name}” ({source_file}), which already wins load order (review stale source before removing).",
                    mod_name = mod_name,
                    source_file = src_file
                )
            };
            (label, p.warning, object_or_file(), explanation)
        }
        FindingKind::SingleSourceOverride => {
            let mod_name = f.source_mod.as_deref().unwrap_or("");
            let src_file = f.source_file.as_deref().unwrap_or("");
            let explanation = if f.detail.is_empty() {
                tf!(
                    "Keeps “{mod_name}” ({source_file}) active over earlier/later load order.",
                    mod_name = mod_name,
                    source_file = src_file
                )
            } else {
                tf!(
                    "Keeps “{mod_name}” ({source_file}) winning over “{other}” in load order.",
                    mod_name = mod_name,
                    source_file = src_file,
                    other = f.detail.as_str()
                )
            };
            (label, p.muted, object_or_file(), explanation)
        }
    }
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
            impact_findings_count: None,
            has_scan: true,
            active_collection: "Default",
            pinned_last: true,
            patch_exists: false,
            vanilla_fios: Vec::new(),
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

        // Single-source load-order overrides do not fail Step 7.
        state.patch_report = Some(Ok(PatchReport {
            single_source_overrides: vec!["events/!!!!!!_drukhal_dpe.1.txt".into()],
            ..Default::default()
        }));
        assert_eq!(completed_steps(&state, &summary), 7);

        // Truly redundant merges keep Step 7 open for optional cleanup.
        state.patch_report = Some(Ok(PatchReport {
            redundant_merges: vec!["events/!!!!!!_drukhal_dpe.2.txt".into()],
            ..Default::default()
        }));
        assert_eq!(completed_steps(&state, &summary), 6);

        // Brace errors keep Step 7 incomplete.
        state.patch_report = Some(Ok(PatchReport {
            brace_errors: vec!["common/buildings/bad.txt: unclosed `{`".into()],
            ..Default::default()
        }));
        assert_eq!(completed_steps(&state, &summary), 6);

        // Unpinned patch keeps Step 7 incomplete even with a clean report.
        state.patch_report = Some(Ok(PatchReport::default()));
        summary.pinned_last = false;
        assert_eq!(completed_steps(&state, &summary), 6);
    }

    #[test]
    fn format_duration_renders_human_units() {
        assert_eq!(format_duration(42.3), "42s");
        assert_eq!(format_duration(198.0), "3m 18s");
        assert_eq!(format_duration(4320.0), "1h 12m");
    }
}
