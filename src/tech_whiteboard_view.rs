//! Interactive Tech Tree Whiteboard: tier-column layout, prerequisite rewiring
//! with cycle rejection, inline SVG Bezier connectors (via `iced::widget::svg`),
//! and atomic validate-then-snapshot-then-save to the active merged patch.
//!
//! Adapted from Codex: Stellaris `catalog/tech_tree.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use drukhal_core::catalog::CatalogIndex;
use drukhal_core::catalog::tech_tree::{self, TechNode};
use drukhal_core::merge::snapshot;
use drukhal_core::merge::validate;
use iced::widget::{button, column, container, row, scrollable, space, svg, text, text_input};
use iced::{Border, Element, Fill, Length};

use crate::library::Library;
use crate::palette::{Palette, Rgb};
use crate::style::{MONO, c, chip, filter_chip, ghost, pill, search_field, surface};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AreaFilter {
    All,
    Physics,
    Society,
    Engineering,
}

#[derive(Debug, Clone)]
pub enum Message {
    Back,
    Area(AreaFilter),
    Search(String),
    Focus(Option<String>),
    MoveTier(String, i32),
    OpenRewire(String),
    RewireEdited(String),
    ApplyRewire,
    CancelRewire,
    DiscardAll,
    SaveToPatch,
}

#[derive(Debug, Clone)]
struct RewireState {
    tech_id: String,
    draft: String,
    error: Option<String>,
}

pub struct State {
    area: AreaFilter,
    search: String,
    focus: Option<String>,
    pending_tiers: HashMap<String, u32>,
    pending_prereqs: HashMap<String, Vec<String>>,
    rewire: Option<RewireState>,
    error: Option<String>,
    saved_notice: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            area: AreaFilter::All,
            search: String::new(),
            focus: None,
            pending_tiers: HashMap::new(),
            pending_prereqs: HashMap::new(),
            rewire: None,
            error: None,
            saved_notice: None,
        }
    }

    fn effective_tier(&self, node: &TechNode) -> Option<u32> {
        self.pending_tiers.get(&node.id).copied().or(node.tier)
    }

    fn effective_prereqs<'a>(&'a self, node: &'a TechNode) -> &'a [String] {
        self.pending_prereqs.get(&node.id).map(Vec::as_slice).unwrap_or(node.prerequisites.as_slice())
    }

    fn is_dirty(&self, id: &str) -> bool {
        self.pending_tiers.contains_key(id) || self.pending_prereqs.contains_key(id)
    }

    fn dirty_ids(&self) -> Vec<String> {
        let mut set: HashSet<String> = self.pending_tiers.keys().cloned().collect();
        set.extend(self.pending_prereqs.keys().cloned());
        let mut out: Vec<String> = set.into_iter().collect();
        out.sort();
        out
    }

    fn effective_graph(&self, catalog: &CatalogIndex) -> tech_tree::TechGraph {
        let mut g = catalog.tech_graph.clone();
        for (id, &t) in &self.pending_tiers {
            if let Some(n) = g.nodes.get_mut(id) {
                n.tier = Some(t);
            }
        }
        for (id, prereqs) in &self.pending_prereqs {
            if let Some(n) = g.nodes.get_mut(id) {
                n.prerequisites = prereqs.clone();
            }
        }
        g
    }

    /// Returns `true` when `Message::Back` was triggered.
    pub fn update(&mut self, library: &mut Library, catalog: &Arc<CatalogIndex>, message: Message) -> (bool, Option<(String, bool)>) {
        match message {
            Message::Back => (true, None),
            Message::Area(a) => {
                self.area = a;
                (false, None)
            }
            Message::Search(q) => {
                self.search = q;
                (false, None)
            }
            Message::Focus(f) => {
                self.focus = f;
                (false, None)
            }
            Message::MoveTier(id, delta) => {
                self.error = None;
                self.saved_notice = None;
                if let Some(node) = catalog.tech_graph.nodes.get(&id) {
                    let cur = self.effective_tier(node).unwrap_or(0) as i32;
                    let next = (cur + delta).max(0) as u32;
                    if Some(next) == node.tier {
                        self.pending_tiers.remove(&id);
                    } else {
                        self.pending_tiers.insert(id, next);
                    }
                }
                (false, None)
            }
            Message::OpenRewire(id) => {
                if let Some(node) = catalog.tech_graph.nodes.get(&id) {
                    if node.has_complex_prerequisites {
                        self.error = Some(t!("Prerequisites use nested logic (OR/AND/NOR/NOT); rewiring is locked for safety."));
                        return (false, None);
                    }
                    let draft = self.effective_prereqs(node).join(", ");
                    self.rewire = Some(RewireState {
                        tech_id: id,
                        draft,
                        error: None,
                    });
                }
                (false, None)
            }
            Message::RewireEdited(val) => {
                if let Some(rw) = &mut self.rewire {
                    rw.draft = val;
                    rw.error = None;
                }
                (false, None)
            }
            Message::ApplyRewire => {
                let Some((tech_id, draft)) = self.rewire.as_ref().map(|rw| (rw.tech_id.clone(), rw.draft.clone())) else {
                    return (false, None);
                };
                let proposed: Vec<String> = draft
                    .split([',', ' ', '\n'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                let graph = self.effective_graph(catalog);
                if let Some(cycle) = tech_tree::detect_cycle(&graph, &tech_id, &proposed) {
                    if let Some(rw) = &mut self.rewire {
                        rw.error = Some(tf!("Cycle detected: {path}", path = cycle.join(" → ")));
                    }
                    return (false, None);
                }
                self.rewire = None;
                if let Some(orig) = catalog.tech_graph.nodes.get(&tech_id)
                    && orig.prerequisites == proposed
                {
                    self.pending_prereqs.remove(&tech_id);
                } else {
                    self.pending_prereqs.insert(tech_id, proposed);
                }
                self.error = None;
                self.saved_notice = None;
                (false, None)
            }
            Message::CancelRewire => {
                self.rewire = None;
                (false, None)
            }
            Message::DiscardAll => {
                self.pending_tiers.clear();
                self.pending_prereqs.clear();
                self.rewire = None;
                self.error = None;
                self.saved_notice = None;
                (false, None)
            }
            Message::SaveToPatch => {
                let dirty = self.dirty_ids();
                if dirty.is_empty() {
                    return (false, None);
                }
                // 1. Rewrite and validate EVERY dirty tech before touching disk.
                let mut validated: Vec<(String, String)> = Vec::with_capacity(dirty.len());
                for id in &dirty {
                    let Some(node) = catalog.tech_graph.nodes.get(id) else {
                        continue;
                    };
                    let new_tier = self.pending_tiers.get(id).copied();
                    let new_prereqs = self.pending_prereqs.get(id).map(Vec::as_slice);
                    let rewritten = match tech_tree::rewrite_tech_block(&node.raw_script, new_tier, new_prereqs) {
                        Ok(s) => s,
                        Err(e) => {
                            let msg = tf!("{id}: {error}", id = id, error = e);
                            self.error = Some(msg.clone());
                            return (false, Some((msg, true)));
                        }
                    };
                    let checked = validate::validate_object_since("common/technology", id, &rewritten, None, &[], &[], None);
                    if !checked.is_ok() {
                        let summary = checked.error_summary().unwrap_or_else(|| t!("validation failed"));
                        let msg = tf!("Aborted before write — {id}: {error}", id = id, error = summary);
                        self.error = Some(msg.clone());
                        return (false, Some((msg, true)));
                    }
                    validated.push((id.clone(), checked.normalized));
                }

                // 2. Take one snapshot before batch patch writes.
                let target = library.patch_target();
                if let Err(e) = snapshot::take(&library.user_dir, &target, &library.backup_dir, "Before Tech Tree Whiteboard changes") {
                    let msg = tf!("Could not back up patch before saving: {error}", error = e);
                    self.error = Some(msg.clone());
                    return (false, Some((msg, true)));
                }

                // 3. Save each validated tech to the active merged patch.
                let saved_count = validated.len();
                for (id, script) in validated {
                    if let Err(e) = library.save_merge("common/technology", &id, &script, Vec::new()) {
                        self.error = Some(e.clone());
                        return (false, Some((e, true)));
                    }
                }
                library.state.pin_patch();
                self.pending_tiers.clear();
                self.pending_prereqs.clear();
                self.error = None;
                let msg = tnf!(
                    "Saved {count} tech edit to the merged patch.",
                    "Saved {count} tech edits to the merged patch.",
                    count = saved_count
                );
                self.saved_notice = Some(msg.clone());
                (false, Some((msg, false)))
            }
        }
    }

    fn area_color(area: &str, p: &Palette) -> Rgb {
        match area.to_ascii_lowercase().as_str() {
            "physics" => Rgb::new(96, 165, 250),
            "society" => p.success,
            "engineering" => p.warning,
            _ => p.muted,
        }
    }

    fn build_bezier_svg(&self, columns: &BTreeMap<Option<u32>, Vec<&TechNode>>, p: &Palette) -> Option<Vec<u8>> {
        let mut pos: HashMap<&str, (f32, f32, &str)> = HashMap::new();
        let col_w = 180.0f32;
        let row_h = 26.0f32;
        let mut max_rows = 1usize;
        for (ci, (_, nodes)) in columns.iter().enumerate() {
            max_rows = max_rows.max(nodes.len().min(18));
            for (ri, node) in nodes.iter().take(18).enumerate() {
                pos.insert(node.id.as_str(), (ci as f32 * col_w + 90.0, ri as f32 * row_h + 18.0, node.area.as_str()));
            }
        }
        let width = (columns.len().max(1) as f32 * col_w).max(360.0);
        let height = (max_rows as f32 * row_h + 24.0).clamp(110.0, 220.0);
        let stroke_bg = format!("#{:02x}{:02x}{:02x}", p.container_low.r, p.container_low.g, p.container_low.b);
        let accent = format!("#{:02x}{:02x}{:02x}", p.accent.r, p.accent.g, p.accent.b);
        let muted = format!("#{:02x}{:02x}{:02x}", p.muted.r, p.muted.g, p.muted.b);
        let y_scale = (height - 20.0) / (max_rows.max(1) as f32 * row_h);

        let mut svg_doc = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.0}" height="{height:.0}" viewBox="0 0 {width:.0} {height:.0}"><rect width="100%" height="100%" rx="10" fill="{stroke_bg}"/>"#
        );
        let mut edges = 0usize;
        for nodes in columns.values() {
            for node in nodes.iter().take(18) {
                let Some(&(tx, ty, _)) = pos.get(node.id.as_str()) else { continue };
                for pre in self.effective_prereqs(node) {
                    let Some(&(sx, sy, _)) = pos.get(pre.as_str()) else { continue };
                    let y1 = 10.0 + sy * y_scale;
                    let y2 = 10.0 + ty * y_scale;
                    let mx = (sx + tx) * 0.5;
                    let active = self.focus.as_deref() == Some(node.id.as_str()) || self.focus.as_deref() == Some(pre.as_str());
                    let color = if active { &accent } else { &muted };
                    let opacity = if active { "0.95" } else { "0.35" };
                    let sw = if active { "2" } else { "1" };
                    svg_doc.push_str(&format!(
                        r#"<path d="M{sx:.1},{y1:.1} C{mx:.1},{y1:.1} {mx:.1},{y2:.1} {tx:.1},{y2:.1}" fill="none" stroke="{color}" stroke-opacity="{opacity}" stroke-width="{sw}"/>"#
                    ));
                    edges += 1;
                    if edges >= 240 {
                        break;
                    }
                }
            }
        }
        for (id, &(x, y, area)) in &pos {
            let cy = 10.0 + y * y_scale;
            let rgb = Self::area_color(area, p);
            let fill = format!("#{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b);
            let r = if self.focus.as_deref() == Some(*id) { "4.5" } else { "2.8" };
            svg_doc.push_str(&format!(r#"<circle cx="{x:.1}" cy="{cy:.1}" r="{r}" fill="{fill}"/>"#));
        }
        svg_doc.push_str("</svg>");
        Some(svg_doc.into_bytes())
    }

    pub fn view<'a>(&'a self, catalog: &'a CatalogIndex, p: &'a Palette) -> Element<'a, Message> {
        let back = button(text(t!("← Catalog")).size(13))
            .padding([6, 12])
            .on_press(Message::Back)
            .style(move |_, s| pill(p.container_high, p.on_window, s));

        let mut area_row = row![].spacing(6);
        for (af, label) in [
            (AreaFilter::All, t!("All")),
            (AreaFilter::Physics, t!("Physics")),
            (AreaFilter::Society, t!("Society")),
            (AreaFilter::Engineering, t!("Engineering")),
        ] {
            let active = self.area == af;
            area_row = area_row.push(
                button(text(label).size(12))
                    .padding([5, 10])
                    .on_press(Message::Area(af))
                    .style(move |_, s| filter_chip(p, active, s)),
            );
        }

        let search = text_input(&t!("Search techs…"), &self.search)
            .on_input(Message::Search)
            .padding([6, 12])
            .width(220)
            .style(move |_, s| search_field(p, s));

        let clear_focus = self.focus.as_ref().map(|fid| {
            button(text(tf!("Focus: {id} ×", id = fid.as_str())).size(12))
                .padding([5, 10])
                .on_press(Message::Focus(None))
                .style(move |_, s| pill(p.secondary, p.on_window, s))
        });

        let head = row![
            back,
            text(t!("Tech Tree Whiteboard")).size(19),
            area_row,
            clear_focus.map_or_else(|| space().width(0).into(), Element::from),
            space().width(Fill),
            search
        ]
        .spacing(10)
        .align_y(iced::Center);

        let graph = self.effective_graph(catalog);
        let focus_set: Option<HashSet<String>> = self
            .focus
            .as_deref()
            .map(|fid| tech_tree::get_tech_subgraph(&graph, fid, 3).into_iter().collect());
        let q = self.search.trim().to_ascii_lowercase();

        let mut columns: BTreeMap<Option<u32>, Vec<&TechNode>> = BTreeMap::new();
        for node in catalog.tech_graph.nodes.values() {
            if let Some(keep) = &focus_set
                && !keep.contains(&node.id)
            {
                continue;
            }
            let area_ok = match self.area {
                AreaFilter::All => true,
                AreaFilter::Physics => node.area.eq_ignore_ascii_case("physics"),
                AreaFilter::Society => node.area.eq_ignore_ascii_case("society"),
                AreaFilter::Engineering => node.area.eq_ignore_ascii_case("engineering"),
            };
            if !area_ok {
                continue;
            }
            if !q.is_empty() && !node.id.to_ascii_lowercase().contains(&q) && !node.name.to_ascii_lowercase().contains(&q) {
                continue;
            }
            let tier = self.effective_tier(node);
            columns.entry(tier).or_default().push(node);
        }
        for list in columns.values_mut() {
            list.sort_by_key(|a| a.name.to_lowercase());
        }

        let mut header_items = column![head].spacing(8);
        if let Some(err) = &self.error {
            header_items = header_items.push(text(err.clone()).size(12).color(c(p.error)));
        }
        if let Some(ok) = &self.saved_notice {
            header_items = header_items.push(text(ok.clone()).size(12).color(c(p.success)));
        }

        if let Some(svg_bytes) = self.build_bezier_svg(&columns, p) {
            let handle = svg::Handle::from_memory(svg_bytes);
            header_items = header_items.push(
                container(svg(handle).width(Fill).height(Length::Fixed(130.0)))
                    .width(Fill)
                    .padding(4)
                    .style(move |_| surface(p.container_low, p.on_window, 10.0)),
            );
        }

        if let Some(rw) = &self.rewire {
            let mut box_col = column![
                text(tf!("Rewire prerequisites for {id}", id = rw.tech_id.as_str())).size(13),
                row![
                    text_input(&t!("Comma-separated tech ids"), &rw.draft)
                        .on_input(Message::RewireEdited)
                        .on_submit(Message::ApplyRewire)
                        .padding([6, 10])
                        .width(Fill)
                        .style(move |_, s| crate::style::input_field(p, s)),
                    button(text(t!("Apply")).size(12).color(c(p.on_accent)))
                        .padding([6, 12])
                        .on_press(Message::ApplyRewire)
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    button(text(t!("Cancel")).size(12))
                        .padding([6, 12])
                        .on_press(Message::CancelRewire)
                        .style(move |_, s| ghost(p.muted, s)),
                ]
                .spacing(6),
            ]
            .spacing(4);
            if let Some(err) = &rw.error {
                box_col = box_col.push(text(err.clone()).size(12).color(c(p.error)));
            }
            header_items = header_items.push(
                container(box_col)
                    .padding(10)
                    .width(Fill)
                    .style(move |_| surface(p.container_high, p.on_window, 12.0)),
            );
        }

        // Put Tier 0..N columns left-to-right, with Untiered (`None`) last.
        let mut ordered_keys: Vec<Option<u32>> = columns.keys().copied().filter(Option::is_some).collect();
        ordered_keys.sort();
        if columns.contains_key(&None) {
            ordered_keys.push(None);
        }

        let mut tier_row = row![].spacing(10);
        for key in ordered_keys {
            let Some(nodes) = columns.get(&key) else { continue };
            let title = match key {
                Some(t) => tf!("Tier {tier}", tier = t),
                None => t!("Untiered"),
            };
            let mut col = column![row![text(title).size(14), space().width(Fill), chip(nodes.len().to_string(), p.muted)].align_y(iced::Center)].spacing(6);
            for node in nodes.iter().take(100) {
                let area_rgb = Self::area_color(&node.area, p);
                let dirty = self.is_dirty(&node.id);
                let complex = node.has_complex_prerequisites;
                let prereqs = self.effective_prereqs(node);
                let mut badges = row![].spacing(4);
                if node.is_rare {
                    badges = badges.push(chip(t!("Rare"), Rgb::new(192, 132, 252)));
                }
                if node.is_dangerous {
                    badges = badges.push(chip(t!("Dangerous"), p.error));
                }
                if node.is_repeatable {
                    badges = badges.push(chip(t!("Repeat"), p.accent));
                }
                if dirty {
                    badges = badges.push(chip(t!("Modified"), p.warning));
                }
                let card = container(
                    column![
                        text(node.name.clone()).size(12).color(c(p.on_window)),
                        text(node.id.clone()).size(10).font(MONO).color(c(p.muted)),
                        badges,
                        text(if prereqs.is_empty() {
                            t!("No prerequisites")
                        } else {
                            tf!("Requires: {list}", list = prereqs.join(", "))
                        })
                        .size(10)
                        .color(c(p.muted)),
                        row![
                            button(text("< Tier").size(10))
                                .padding([2, 6])
                                .on_press_maybe((key.unwrap_or(0) > 0).then(|| Message::MoveTier(node.id.clone(), -1)))
                                .style(move |_, s| ghost(p.muted, s)),
                            button(text("Tier >").size(10))
                                .padding([2, 6])
                                .on_press(Message::MoveTier(node.id.clone(), 1))
                                .style(move |_, s| ghost(p.muted, s)),
                            button(text(if complex { t!("Locked") } else { t!("Rewire") }).size(10))
                                .padding([2, 6])
                                .on_press_maybe((!complex).then(|| Message::OpenRewire(node.id.clone())))
                                .style(move |_, s| ghost(if complex { p.muted } else { p.accent }, s)),
                            button(text(t!("Focus")).size(10))
                                .padding([2, 6])
                                .on_press(Message::Focus(Some(node.id.clone())))
                                .style(move |_, s| ghost(p.muted, s)),
                        ]
                        .spacing(2),
                    ]
                    .spacing(3),
                )
                .width(230)
                .padding(8)
                .style(move |_| container::Style {
                    border: Border {
                        radius: 10.0.into(),
                        width: if dirty { 2.0 } else { 1.0 },
                        color: c(if dirty { p.warning } else { area_rgb }),
                    },
                    ..surface(p.container, p.on_window, 10.0)
                });
                col = col.push(card);
            }
            tier_row = tier_row.push(
                container(scrollable(col).height(Fill))
                    .width(248)
                    .padding(6)
                    .style(move |_| surface(p.container_low, p.on_window, 12.0)),
            );
        }

        let dirty_count = self.dirty_ids().len();
        let tray = if dirty_count > 0 {
            Some(
                container(
                    row![
                        text(tnf!("{count} unsaved tech change", "{count} unsaved tech changes", count = dirty_count)).size(13),
                        space().width(Fill),
                        button(text(t!("Discard")).size(13))
                            .padding([6, 12])
                            .on_press(Message::DiscardAll)
                            .style(move |_, s| ghost(p.muted, s)),
                        button(text(t!("Save to Patch")).size(13).color(c(p.on_accent)))
                            .padding([6, 14])
                            .on_press(Message::SaveToPatch)
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                )
                .padding([8, 14])
                .width(Fill)
                .style(move |_| surface(p.container_high, p.on_window, 12.0)),
            )
        } else {
            None
        };

        let mut root = column![
            header_items,
            scrollable(tier_row)
                .direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::new().spacing(6)))
                .height(Fill)
                .width(Fill),
        ]
        .spacing(10)
        .height(Fill);
        if let Some(t) = tray {
            root = root.push(t);
        }
        root.into()
    }
}
