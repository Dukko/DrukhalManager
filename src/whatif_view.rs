//! Two-tab overlay sheet for Disabled-Mod Risk Scorecard and What-If load-order
//! simulation. All simulations run strictly in memory off the UI thread;
//! applying a simulated order uses undoable `State::reorder`.
//!
//! Adapted from Codex: Stellaris `validate/candidates.py` and `validate/whatif.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use drukhal_core::merge::candidates::{self, CandidateScore, RiskTier};
use drukhal_core::merge::scan_cache::ScanCache;
use drukhal_core::merge::whatif::{self, Placement, WhatIfOp, WhatIfReport, WhatIfRequest};
use drukhal_core::mods;
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, text_input};
use iced::{Background, Color, Element, Fill, Task};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, c, card, chip, filter_chip, ghost, icon, icons, pill, search_field, segment, segment_track, surface};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Risk,
    Sandbox,
}

#[derive(Debug, Clone)]
pub enum Message {
    Open,
    Close,
    SwitchTab(Tab),
    RunRisk,
    RiskDone(u64, Vec<CandidateScore>),
    RiskFilter(Option<RiskTier>),
    RiskSearch(String),
    StageEnable(usize, String),
    StageDisable(usize, String),
    RemoveStaged(usize),
    ClearStaged,
    RunSimulation,
    SimulationDone(u64, Box<WhatIfReport>),
    ApplySimulation,
}

pub struct State {
    open: bool,
    tab: Tab,
    risk_loading: bool,
    risk_run: u64,
    risk_scores: Option<Vec<CandidateScore>>,
    risk_filter: Option<RiskTier>,
    risk_search: String,
    staged: Vec<(WhatIfOp, String)>,
    sim_loading: bool,
    sim_run: u64,
    sim_report: Option<WhatIfReport>,
    applied: bool,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            open: false,
            tab: Tab::Risk,
            risk_loading: false,
            risk_run: 0,
            risk_scores: None,
            risk_filter: None,
            risk_search: String::new(),
            staged: Vec::new(),
            sim_loading: false,
            sim_run: 0,
            sim_report: None,
            applied: false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn take_applied(&mut self) -> bool {
        std::mem::take(&mut self.applied)
    }

    pub fn open(&mut self, library: &Library) -> Task<Message> {
        self.open = true;
        self.tab = Tab::Risk;
        self.run_risk(library)
    }

    fn run_risk(&mut self, library: &Library) -> Task<Message> {
        if self.risk_loading {
            return Task::none();
        }
        self.risk_loading = true;
        self.risk_run = self.risk_run.wrapping_add(1);
        let run = self.risk_run;
        let mods = library.state.mods.clone();
        let enabled = library.state.enabled.clone();
        let languages = library.settings.game.languages(&library.user_dir);
        let version = library.game.as_ref().and_then(|g| g.version.clone());
        let signals = library.workshop_signals.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let cache_path = ScanCache::path();
                    let mut cache = ScanCache::load(&cache_path);
                    let scores = candidates::score_disabled(&mods, &enabled, &languages, version.as_deref(), &signals, &mut cache);
                    let _ = cache.save(&cache_path);
                    scores
                })
                .await
                .unwrap_or_default()
            },
            move |scores| Message::RiskDone(run, scores),
        )
    }

    fn run_sim(&mut self, library: &Library) -> Task<Message> {
        if self.sim_loading || self.staged.is_empty() {
            return Task::none();
        }
        self.sim_loading = true;
        self.sim_run = self.sim_run.wrapping_add(1);
        let run = self.sim_run;
        let mods = library.state.mods.clone();
        let enabled = library.state.enabled.clone();
        let ops: Vec<WhatIfOp> = self.staged.iter().map(|(op, _)| op.clone()).collect();
        let languages = library.settings.game.languages(&library.user_dir);
        let version = library.game.as_ref().and_then(|g| g.version.clone());
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let cache_path = ScanCache::path();
                    let mut cache = ScanCache::load(&cache_path);
                    let report = whatif::simulate(&mods, &enabled, &WhatIfRequest { ops }, &languages, version.as_deref(), &mut cache);
                    let _ = cache.save(&cache_path);
                    report
                })
                .await
                .unwrap_or(WhatIfReport {
                    proposed_order: Vec::new(),
                    file_conflicts_delta: 0,
                    object_conflicts_delta: 0,
                    new_file_conflicts: Vec::new(),
                    resolved_file_conflicts: Vec::new(),
                    new_object_conflicts: Vec::new(),
                    resolved_object_conflicts: Vec::new(),
                    winner_changes: Vec::new(),
                    new_dep_issues: Vec::new(),
                    resolved_dep_issues: Vec::new(),
                    replace_path_warnings: Vec::new(),
                })
            },
            move |report| Message::SimulationDone(run, Box::new(report)),
        )
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Option<(String, bool)>) {
        match message {
            Message::Open => (self.open(library), None),
            Message::Close => {
                self.open = false;
                (Task::none(), None)
            }
            Message::SwitchTab(tab) => {
                self.tab = tab;
                (Task::none(), None)
            }
            Message::RunRisk => (self.run_risk(library), None),
            Message::RiskDone(run, scores) => {
                if run == self.risk_run {
                    self.risk_loading = false;
                    self.risk_scores = Some(scores);
                }
                (Task::none(), None)
            }
            Message::RiskFilter(tier) => {
                self.risk_filter = if self.risk_filter == tier { None } else { tier };
                (Task::none(), None)
            }
            Message::RiskSearch(q) => {
                self.risk_search = q;
                (Task::none(), None)
            }
            Message::StageEnable(mod_index, name) => {
                self.staged.push((
                    WhatIfOp::Enable {
                        mod_index,
                        placement: Placement::Bottom,
                    },
                    tf!("Enable “{name}” at bottom", name = name),
                ));
                self.sim_report = None;
                self.tab = Tab::Sandbox;
                (Task::none(), None)
            }
            Message::StageDisable(mod_index, name) => {
                self.staged.push((WhatIfOp::Disable { mod_index }, tf!("Disable “{name}”", name = name)));
                self.sim_report = None;
                (Task::none(), None)
            }
            Message::RemoveStaged(idx) => {
                if idx < self.staged.len() {
                    self.staged.remove(idx);
                    self.sim_report = None;
                }
                (Task::none(), None)
            }
            Message::ClearStaged => {
                self.staged.clear();
                self.sim_report = None;
                (Task::none(), None)
            }
            Message::RunSimulation => (self.run_sim(library), None),
            Message::SimulationDone(run, report) => {
                if run == self.sim_run {
                    self.sim_loading = false;
                    self.sim_report = Some(*report);
                }
                (Task::none(), None)
            }
            Message::ApplySimulation => {
                let Some(report) = self.sim_report.take() else {
                    return (Task::none(), None);
                };
                if !library.state.reorder(report.proposed_order) {
                    self.open = false;
                    return (Task::none(), Some((t!("Simulated order matches the current load order."), false)));
                }
                library.state.pin_patch();
                library.recheck();
                self.staged.clear();
                self.open = false;
                self.applied = true;
                match library.save() {
                    Ok(msg) => (Task::none(), Some((msg, false))),
                    Err(e) => (Task::none(), Some((e, true))),
                }
            }
        }
    }

    pub fn overlay<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
        if !self.open {
            return None;
        }
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(move |_| container::Style {
            background: Some(Background::Color(Color { a: 0.45, ..Color::BLACK })),
            ..container::Style::default()
        }))
        .on_press(Message::Close);

        let on_risk = self.tab == Tab::Risk;
        let tabs = container(
            row![
                button(text(t!("Disabled Risk")).size(13))
                    .padding([6, 12])
                    .on_press(Message::SwitchTab(Tab::Risk))
                    .style(move |_, s| segment(p, on_risk, false, s)),
                button(text(tf!("What-If Sandbox ({count})", count = self.staged.len())).size(13))
                    .padding([6, 12])
                    .on_press(Message::SwitchTab(Tab::Sandbox))
                    .style(move |_, s| segment(p, !on_risk, false, s)),
            ]
            .spacing(2),
        )
        .padding(3)
        .style(move |_| segment_track(p));

        let header = row![
            column![
                text(t!("What-If & Disabled Risk")).size(20),
                text(t!("Score disabled mods or preview load-order changes without touching disk."))
                    .size(12)
                    .color(c(p.muted)),
            ]
            .spacing(2)
            .width(Fill),
            tabs,
            button(text(t!("Close")).size(13))
                .padding([7, 14])
                .on_press(Message::Close)
                .style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(12)
        .align_y(iced::Center);

        let body: Element<'a, Message> = match self.tab {
            Tab::Risk => self.risk_tab(p),
            Tab::Sandbox => self.sandbox_tab(library, p),
        };

        let sheet = container(opaque(
            container(column![header, body].spacing(12).height(Fill))
                .padding(20)
                .width(900)
                .height(640)
                .style(move |_| card(p)),
        ))
        .center(Fill)
        .padding(24);

        Some(stack![scrim, sheet].into())
    }

    fn tier_color(tier: RiskTier, p: &Palette) -> crate::palette::Rgb {
        match tier {
            RiskTier::Blocked => p.error,
            RiskTier::Conflict => p.warning,
            RiskTier::Caution => p.accent,
            RiskTier::Clean => p.success,
        }
    }

    fn tier_label(tier: RiskTier) -> String {
        match tier {
            RiskTier::Blocked => t!("Blocked"),
            RiskTier::Conflict => t!("Conflict"),
            RiskTier::Caution => t!("Caution"),
            RiskTier::Clean => t!("Clean"),
        }
    }

    fn risk_tab<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let refresh = button(
            row![
                icon(icons::REFRESH, 14, p.on_accent),
                text(if self.risk_loading { t!("Scoring…") } else { t!("Rescore") })
                    .size(13)
                    .color(c(p.on_accent)),
            ]
            .spacing(6)
            .align_y(iced::Center),
        )
        .padding([6, 12])
        .on_press_maybe((!self.risk_loading).then_some(Message::RunRisk))
        .style(move |_, s| pill(p.accent, p.on_accent, s));

        let search = text_input(&t!("Filter disabled mods…"), &self.risk_search)
            .on_input(Message::RiskSearch)
            .padding([6, 12])
            .width(240)
            .style(move |_, s| search_field(p, s));

        let mut filters = row![
            button(text(t!("All")).size(12))
                .padding([5, 10])
                .on_press(Message::RiskFilter(None))
                .style(move |_, s| filter_chip(p, self.risk_filter.is_none(), s))
        ]
        .spacing(6);
        for tier in [RiskTier::Blocked, RiskTier::Conflict, RiskTier::Caution, RiskTier::Clean] {
            let active = self.risk_filter == Some(tier);
            filters = filters.push(
                button(text(Self::tier_label(tier)).size(12))
                    .padding([5, 10])
                    .on_press(Message::RiskFilter(Some(tier)))
                    .style(move |_, s| filter_chip(p, active, s)),
            );
        }

        let controls = row![filters, space().width(Fill), search, refresh].spacing(8).align_y(iced::Center);

        let Some(scores) = &self.risk_scores else {
            return column![
                controls,
                container(
                    text(if self.risk_loading {
                        t!("Scoring disabled mods against the active load order…")
                    } else {
                        t!("Click Rescore to analyze disabled mods.")
                    })
                    .size(13)
                    .color(c(p.muted))
                )
                .center(Fill),
            ]
            .spacing(10)
            .height(Fill)
            .into();
        };

        let q = self.risk_search.trim().to_ascii_lowercase();
        let shown: Vec<&CandidateScore> = scores
            .iter()
            .filter(|s| self.risk_filter.is_none_or(|t| s.tier == t))
            .filter(|s| q.is_empty() || s.name.to_ascii_lowercase().contains(&q))
            .collect();

        let mut rows = column![].spacing(6);
        if shown.is_empty() {
            rows = rows.push(text(t!("No disabled mods match the current filter.")).size(13).color(c(p.muted)));
        } else {
            for s in shown.into_iter().take(200) {
                let reason_line = if s.reasons.is_empty() {
                    t!("No overlaps or warnings detected.")
                } else {
                    s.reasons.join(" · ")
                };
                rows = rows.push(
                    container(
                        row![
                            chip(Self::tier_label(s.tier), Self::tier_color(s.tier, p)),
                            column![text(s.name.clone()).size(13), text(reason_line).size(11).color(c(p.muted)),]
                                .spacing(2)
                                .width(Fill),
                            chip(
                                tf!(
                                    "GP:{gp} Obj:{obj} Asset:{asset}",
                                    gp = s.gameplay_overlaps,
                                    obj = s.object_overlaps,
                                    asset = s.asset_overlaps
                                ),
                                p.muted
                            ),
                            button(text(t!("Simulate Enable")).size(12))
                                .padding([5, 10])
                                .on_press(Message::StageEnable(s.mod_index, s.name.clone()))
                                .style(move |_, st| pill(p.container_high, p.on_window, st)),
                        ]
                        .spacing(8)
                        .align_y(iced::Center),
                    )
                    .padding([8, 12])
                    .width(Fill)
                    .style(move |_| surface(p.container_high, p.on_window, 12.0)),
                );
            }
        }

        column![controls, scrollable(rows).height(Fill)].spacing(10).height(Fill).into()
    }

    fn sandbox_tab<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let mut staged_col = column![text(t!("Staged changes")).size(13).color(c(p.muted))].spacing(6);
        if self.staged.is_empty() {
            staged_col = staged_col.push(
                text(t!("Use “Simulate Enable” on Disabled Risk, or stage disabling an enabled mod below."))
                    .size(12)
                    .color(c(p.muted)),
            );
        } else {
            for (idx, (_, label)) in self.staged.iter().enumerate() {
                staged_col = staged_col.push(
                    row![
                        text(label.clone()).size(13).width(Fill),
                        button(text(t!("Remove")).size(11))
                            .padding([4, 8])
                            .on_press(Message::RemoveStaged(idx))
                            .style(move |_, s| ghost(p.muted, s)),
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                );
            }
        }

        let quick_disable = row![
            text(t!("Quick disable:")).size(12).color(c(p.muted)),
            scrollable(
                row(library.state.enabled.iter().take(40).filter_map(|&idx| {
                    let m = library.state.mods.get(idx)?;
                    if drukhal_core::merge::patch::is_patch(&m.id) {
                        return None;
                    }
                    let name = mods::display_name(m).to_owned();
                    Some(
                        button(text(name.clone()).size(11))
                            .padding([4, 8])
                            .on_press(Message::StageDisable(idx, name))
                            .style(move |_, s| pill(p.container_high, p.on_window, s))
                            .into(),
                    )
                }))
                .spacing(4),
            )
            .direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::new().spacing(2))),
        ]
        .spacing(8)
        .align_y(iced::Center);

        let run_btn = button(
            text(if self.sim_loading { t!("Simulating…") } else { t!("Run Simulation") })
                .size(13)
                .color(c(p.on_accent)),
        )
        .padding([7, 14])
        .on_press_maybe((!self.sim_loading && !self.staged.is_empty()).then_some(Message::RunSimulation))
        .style(move |_, s| pill(p.accent, p.on_accent, s));

        let clear_btn = button(text(t!("Clear")).size(13))
            .padding([7, 12])
            .on_press_maybe((!self.staged.is_empty()).then_some(Message::ClearStaged))
            .style(move |_, s| ghost(p.muted, s));

        let apply_btn = button(text(t!("Apply to Load Order")).size(13).color(c(p.on_accent)))
            .padding([7, 14])
            .on_press_maybe(self.sim_report.is_some().then_some(Message::ApplySimulation))
            .style(move |_, s| pill(p.success, p.on_accent, s));

        let actions = row![run_btn, clear_btn, space().width(Fill), apply_btn].spacing(8).align_y(iced::Center);

        let report_view: Element<'a, Message> = match &self.sim_report {
            None => text(t!("Run the simulation to inspect conflict, winner, and dependency deltas."))
                .size(13)
                .color(c(p.muted))
                .into(),
            Some(r) => {
                let mut col = column![
                    row![
                        chip(
                            tf!("Files {delta}", delta = format!("{:+}", r.file_conflicts_delta)),
                            if r.file_conflicts_delta > 0 { p.warning } else { p.success }
                        ),
                        chip(
                            tf!("Objects {delta}", delta = format!("{:+}", r.object_conflicts_delta)),
                            if r.object_conflicts_delta > 0 { p.warning } else { p.success }
                        ),
                        chip(tf!("Winners changed: {count}", count = r.winner_changes.len()), p.accent),
                        chip(
                            tf!("New dep warnings: {count}", count = r.new_dep_issues.len()),
                            if r.new_dep_issues.is_empty() { p.muted } else { p.warning }
                        ),
                    ]
                    .spacing(6),
                ]
                .spacing(6);
                for w in &r.replace_path_warnings {
                    col = col.push(text(format!("⚠ {w}")).size(12).color(c(p.warning)));
                }
                for d in &r.new_dep_issues {
                    col = col.push(text(format!("⚠ {d}")).size(12).color(c(p.warning)));
                }
                for wc in r.winner_changes.iter().take(40) {
                    col = col.push(
                        text(format!("[{}] {}: {} → {}", wc.kind, wc.target, wc.before_winner, wc.after_winner))
                            .size(11)
                            .font(MONO)
                            .color(c(p.on_window)),
                    );
                }
                scrollable(col).height(Fill).into()
            }
        };

        column![staged_col, quick_disable, actions, report_view].spacing(10).height(Fill).into()
    }
}
