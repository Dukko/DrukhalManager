use super::*;
use crate::code_editor;
use iced::widget::{column, row};

/// Whether the diff workbench renders Focused (1A: tabbed source + draft) or
/// Expanded (1B: all sources + draft side by side) for the available width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DiffLayoutMode {
    Focused,
    Expanded,
}

const EXPANDED_MOD_MIN: f32 = 335.0;
const EXPANDED_DRAFT_MIN: f32 = 365.0;
const EXPANDED_BASE_MIN: f32 = 260.0;

pub(super) fn diff_layout_mode(width: f32, mods: usize, has_base: bool) -> DiffLayoutMode {
    if mods == 0 {
        return DiffLayoutMode::Focused;
    }
    let gaps = PANE_GAP * (mods + usize::from(has_base)) as f32;
    let required = mods as f32 * EXPANDED_MOD_MIN + EXPANDED_DRAFT_MIN + if has_base { EXPANDED_BASE_MIN } else { 0.0 } + gaps;
    if width >= required {
        DiffLayoutMode::Expanded
    } else {
        DiffLayoutMode::Focused
    }
}

/// How the diff view divides its width between the mod panes and the draft.
pub(super) struct PaneLayout {
    pub(super) mod_width: Length,
    pub(super) base_width: Length,
    pub(super) draft: Length,
    /// Whether the mod panes sit in a sideways scroll.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) scroll: bool,
    /// Rough widths in pixels, to size what a header can show.
    pub(super) mod_px: f32,
    pub(super) draft_px: f32,
}

pub(super) fn pane_layout(width: f32, mods: usize, base: bool) -> PaneLayout {
    let panes = mods + usize::from(base);
    let portions = 2 * mods + usize::from(base);
    let gaps = PANE_GAP * panes.saturating_sub(1) as f32;
    let share = (width - PANE_GAP) * portions as f32 / (portions + 2) as f32;
    let flat_mod = (share - gaps) * 2.0 / portions as f32;
    if flat_mod >= MOD_PANE_MIN {
        return PaneLayout {
            mod_width: Length::FillPortion(2),
            base_width: Length::FillPortion(1),
            draft: Length::FillPortion(2),
            scroll: false,
            mod_px: flat_mod,
            draft_px: (width - PANE_GAP) * 2.0 / (portions + 2) as f32,
        };
    }
    let draft = (width * 0.4).max(DRAFT_PANE_MIN);
    let room = (width - draft - PANE_GAP).max(0.0);
    let scroll = MOD_PANE_MIN * panes as f32 + gaps > room;
    PaneLayout {
        mod_width: if scroll { Length::Fixed(MOD_PANE_MIN) } else { Length::FillPortion(2) },
        base_width: if scroll { Length::Fixed(MOD_PANE_MIN) } else { Length::FillPortion(1) },
        draft: Length::Fixed(draft),
        scroll,
        mod_px: if scroll { MOD_PANE_MIN } else { (room - gaps) * 2.0 / portions as f32 },
        draft_px: draft,
    }
}

/// What a pane's computed diff depends on. The merged text is the cache
/// key: editing it invalidates every pane's highlighting and block menu. The
/// selected difference is not: moving it only changes which lines are lit.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct PaneKey {
    pub(super) item: Item,
    pub(super) version: usize,
    pub(super) merge: String,
    pub(super) compare: Compare,
    pub(super) ignore_spacing: bool,
}

/// Where a line in the editable merge draft originated relative to the sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DraftOrigin {
    Unchanged,
    Winner,
    OtherMod,
    Edited,
}

/// Everything a version pane needs to draw, computed once per key.
#[derive(Debug, Clone, Default)]
pub(super) struct PaneData {
    pub(super) lines: Vec<String>,
    pub(super) block: Vec<Option<Block>>,
    pub(super) differs: Vec<bool>,
    pub(super) from_base: Vec<bool>,
    pub(super) shared: Vec<bool>,
    pub(super) draft_origins: Vec<DraftOrigin>,
    pub(super) diff: Diff,
    /// The merge against the base game, for the draft pane when the base
    /// game is shown: what its reference pane scrolls by.
    pub(super) base_diff: Diff,
    /// The runs of the version's lines Changed Lines Only folds away.
    pub(super) fold_runs: Vec<Range<usize>>,
}

/// Why one line of a version pane is tinted. The cached diff flags above
/// are turned into a translucent background for each line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LineTint {
    Plain,
    /// A line the other version doesn't have (or that another version
    /// would add to the merge).
    Differs,
    /// A line all the mods changed the same way from the base game.
    Shared,
    /// A line this mod changed from the base game.
    FromBase,
    /// A line merged from a non-winning mod into the draft.
    MergedAddition,
    /// A hand- or AI-synthesized line unique to the draft.
    ManualEdit,
    /// A line in the currently selected difference, on either side.
    Change,
    /// The marker standing for a folded run of lines.
    Folded,
}

impl LineTint {
    pub(super) fn color(self, p: &Palette) -> Option<Color> {
        match self {
            Self::Plain => None,
            Self::Folded => Some(alpha(p.outline, 0.25)),
            Self::Differs => Some(alpha(p.error, 0.11)),
            Self::Shared => Some(alpha(p.success, 0.16)),
            Self::FromBase => Some(alpha(p.accent, 0.14)),
            Self::MergedAddition => Some(alpha(p.success, 0.08)),
            Self::ManualEdit => Some(alpha(p.accent, 0.08)),
            Self::Change => Some(alpha(p.warning, 0.24)),
        }
    }
}

/// Turns a pane's cached diff data into one tint per line, with the lines of
/// the selected difference (`lit`) marked. Kept separate so the tinting can
/// be tested without a renderer.
pub(super) fn line_tints(data: &PaneData, base_mode: bool, lit: Range<usize>) -> Vec<LineTint> {
    (0..data.lines.len())
        .map(|k| {
            if lit.contains(&k) {
                LineTint::Change
            } else if base_mode {
                if data.shared.get(k).copied().unwrap_or(false) {
                    LineTint::Shared
                } else if data.from_base.get(k).copied().unwrap_or(false) {
                    LineTint::FromBase
                } else {
                    LineTint::Plain
                }
            } else if let Some(&origin) = data.draft_origins.get(k) {
                match origin {
                    DraftOrigin::Unchanged | DraftOrigin::Winner => LineTint::Plain,
                    DraftOrigin::OtherMod => LineTint::MergedAddition,
                    DraftOrigin::Edited => LineTint::ManualEdit,
                }
            } else if data.differs.get(k).copied().unwrap_or(false) {
                LineTint::Differs
            } else {
                LineTint::Plain
            }
        })
        .collect()
}

/// Maps per-line diff/provenance state to left-gutter accent bars.
pub(super) fn gutter_bars(data: &PaneData, base_mode: bool, lit: Range<usize>, p: &Palette) -> Vec<Option<Color>> {
    (0..data.lines.len())
        .map(|k| {
            if lit.contains(&k) {
                Some(c(p.warning))
            } else if base_mode {
                if data.shared.get(k).copied().unwrap_or(false) {
                    Some(c(p.success))
                } else if data.from_base.get(k).copied().unwrap_or(false) {
                    Some(c(p.accent))
                } else {
                    None
                }
            } else if let Some(&origin) = data.draft_origins.get(k) {
                match origin {
                    DraftOrigin::Unchanged => None,
                    DraftOrigin::Winner => Some(alpha(p.muted, 0.55)),
                    DraftOrigin::OtherMod => Some(c(p.success)),
                    DraftOrigin::Edited => Some(c(p.accent)),
                }
            } else if data.differs.get(k).copied().unwrap_or(false) {
                Some(alpha(p.error, 0.85))
            } else {
                None
            }
        })
        .collect()
}

/// Computes inline hunk pills (`+ Add` / `⇄ Use`) at the start line of each hunk
/// in a read-only source pane.
pub(super) fn source_inline_actions(data: &PaneData, base_mode: bool, p: &Palette) -> Vec<Option<code_editor::InlineAction>> {
    let mut actions = vec![None; data.lines.len()];
    if base_mode || !data.draft_origins.is_empty() {
        return actions;
    }
    for h in &data.diff.hunks {
        if h.right.is_empty() || h.right.start >= data.lines.len() {
            continue;
        }
        let action = if h.left.is_empty() {
            code_editor::InlineAction {
                label: t!("+ Add"),
                bg: c(p.container_high.mix(p.success, 0.24)),
                fg: c(p.success),
                border: c(p.container_high.mix(p.success, 0.55)),
            }
        } else {
            code_editor::InlineAction {
                label: t!("⇄ Use"),
                bg: c(p.container_high.mix(p.accent, 0.24)),
                fg: c(p.accent),
                border: c(p.container_high.mix(p.accent, 0.55)),
            }
        };
        actions[h.right.start] = Some(action);
    }
    actions
}

/// One line of the change preview: normal text on a tinted background.
pub(super) fn preview_row<'a>(line: String, p: &'a Palette, tint: Color) -> Element<'a, Message> {
    container(
        text(line.replace('\t', "    "))
            .font(MONO)
            .size(11)
            .color(c(p.on_window))
            .wrapping(text::Wrapping::None),
    )
    .padding([0, 4])
    .width(Fill)
    .height(PREVIEW_ROW)
    .clip(true)
    .style(move |_| container::Style {
        background: Some(Background::Color(tint)),
        ..Default::default()
    })
    .into()
}

/// The lines a change bar previews for hunk `hunk`: what the merge has there
/// (`false`) and what `source` would put in its place (`true`).
pub(super) fn preview_lines(d: &Diff, source: &Source, merge: &[String], hunk: usize) -> Vec<(String, bool)> {
    let Some(h) = d.hunks.get(hunk) else { return Vec::new() };
    let from = merge
        .iter()
        .skip(h.left.start)
        .take(h.left.end.saturating_sub(h.left.start))
        .take(6)
        .map(|line| (format!("− {line}"), false));
    let to = source
        .text
        .lines()
        .skip(h.right.start)
        .take(h.right.end.saturating_sub(h.right.start))
        .take(6)
        .map(|line| (format!("+ {line}"), true));
    from.chain(to).collect()
}

/// The dedicated merge pane, just past the read-only source panes. Keeping
/// it separate means every mod's actual version stays visible, including the
/// one whose copy seeds the draft.
pub(super) fn editable_version(v: &Versions) -> usize {
    v.sources.len()
}

/// The block under (or nearest to) a line of a read-only pane. A right-click
/// can land on a line outside any block; that falls back to the closest one.
pub(super) fn block_at_line(data: &PaneData, line: usize) -> Option<Block> {
    if let Some(block) = data.block.get(line).copied().flatten() {
        return Some(block);
    }
    data.block
        .iter()
        .enumerate()
        .filter_map(|(k, block)| block.map(|block| (k, block)))
        .min_by_key(|(k, _)| k.abs_diff(line))
        .map(|(_, block)| block)
}

/// The difference whose lines in the version include `line`.
pub(super) fn difference_at(diff: &Diff, line: usize) -> Option<usize> {
    diff.hunks.iter().position(|h| h.right.contains(&line))
}

/// A new buffer holding `text`, with the cursor and the first visible line
/// of `old` kept as far as the new text allows.
pub(crate) fn rebuilt(old: &code_editor::Content, text: &str) -> code_editor::Content {
    let (cursor, top) = (old.cursor(), old.scroll_top());
    let mut fresh = code_editor::Content::with_text(text);
    let line = cursor.position.line.min(fresh.line_count().saturating_sub(1));
    let column = fresh.line(line).map_or(0, |l| cursor.position.column.min(l.text.chars().count()));
    fresh.move_to(text_editor::Cursor {
        position: text_editor::Position { line, column },
        selection: None,
    });
    if let Some(top) = top {
        fresh.scroll_to_line(clamp_top(top, fresh.line_count()));
    }
    fresh
}

/// The line a pane's top maps to: the buffer can be scrolled past its end
/// until the next layout clamps it.
pub(crate) fn clamp_top(top: f32, lines: usize) -> usize {
    top.round().clamp(0.0, lines.saturating_sub(1) as f32) as usize
}

/// Height of one line in the base game's reference pane.
pub(super) const BASE_ROW_HEIGHT: f32 = 20.0;

/// The line on the other side of an aligned diff that sits beside `line`:
/// the left side's when `from_left`, else the right's. A line with no
/// partner (inside an added or removed run) maps to the next line the other
/// side has, so the other pane waits at the start of the block.
pub(crate) fn counterpart(rows: &[diff::Row], from_left: bool, line: usize) -> Option<usize> {
    let mine = |r: &diff::Row| if from_left { r.left } else { r.right };
    let theirs = |r: &diff::Row| if from_left { r.right } else { r.left };
    let at = rows.iter().position(|r| mine(r) == Some(line))?;
    rows[at..]
        .iter()
        .find_map(theirs)
        .or_else(|| rows[..at].iter().rev().find_map(theirs).map(|last| last + 1))
}

/// Tracks the last scroll we passed on so the panes' own `on_scroll`
/// echoes don't start a loop. See [`Message::Scrolled`].
#[derive(Debug, Default)]
pub(super) struct ScrollSync {
    /// The pane that caused the last scroll we propagated, and its offset.
    pub(super) last: Option<(usize, f32)>,
}

impl ScrollSync {
    /// The panes to scroll to `offset` after `from` scrolled there.
    /// An echo from a pane we just scrolled is ignored.
    pub(super) fn sync(&mut self, from: usize, offset: f32, panes: usize) -> Vec<usize> {
        if !offset.is_finite() {
            return Vec::new();
        }
        if let Some((source, sent)) = self.last
            && source != from
            && (sent - offset).abs() <= SCROLL_EPSILON
        {
            return Vec::new();
        }
        self.last = Some((from, offset));
        (0..panes).filter(|&n| n != from).collect()
    }

    pub(super) fn reset(&mut self) {
        self.last = None;
    }
}

/// Pixels of slack when recognising a scroll echo from a pane we just moved.
pub(super) const SCROLL_EPSILON: f32 = 0.5;

/// How close to the end, in pixels, still counts as reading the latest text.
pub(super) const FOLLOW_SLACK: f32 = 8.0;

/// Whether a scrollable showing `content` pixels through a `view`-pixel
/// window, `offset` pixels down, sits at its end. Content that fits does.
pub(super) fn at_end(offset: f32, view: f32, content: f32) -> bool {
    offset + view + FOLLOW_SLACK >= content
}

pub(super) fn reasoning_id() -> iced::widget::Id {
    iced::widget::Id::new("conflicts-reasoning")
}

/// A stable id for a version pane's scrollable, so scroll commands keep
/// finding it as the merge is edited and conflicts are selected.
pub(super) fn pane_id(index: usize) -> iced::widget::Id {
    iced::widget::Id::from(format!("conflicts-pane-{index}"))
}

/// Reads every version of object `i`, and the base game's. Blocking.
pub(super) fn load_versions(a: &Analysis, i: usize, game_dir: Option<PathBuf>) -> Versions {
    let c = &a.report.objects[i];
    let origins: Vec<(usize, (String, String, PathBuf, String))> = c
        .definitions
        .iter()
        .filter_map(|d| {
            Some((
                d.mod_position,
                (
                    a.ids[d.mod_position].clone(),
                    a.names[d.mod_position].clone(),
                    a.roots[d.mod_position].clone()?,
                    d.file.clone(),
                ),
            ))
        })
        .collect();
    let loaded = merge_dialog_load(&c.category, &c.key, game_dir.as_deref(), origins.iter().map(|(_, o)| o.clone()).collect());
    // Which source each read version is, to place the winner and positions.
    let positions: Vec<usize> = loaded
        .sources
        .iter()
        .map(|s| origins.iter().find(|(_, o)| o.1 == s.label && o.3 == s.file).map_or(0, |(p, _)| *p))
        .collect();
    let winner = c.winner().and_then(|(w, reason)| {
        let d = &c.definitions[w];
        loaded
            .sources
            .iter()
            .position(|s| s.file == d.file && s.label == a.names[d.mod_position])
            .map(|at| (at, reason))
    });
    let inline = inline_differences(a, &loaded.sources, &positions, winner.map(|(w, _)| w), game_dir.as_deref());
    Versions {
        item: Item::Object(i),
        vanilla: loaded.vanilla,
        sources: loaded.sources,
        positions,
        prints: loaded.prints,
        missing: loaded.missing,
        winner,
        inline,
    }
}

/// For each version, the inline scripts it and the version the game uses
/// differ on. The game's version stands for the merge as it starts. Blocking.
pub(super) fn inline_differences(
    a: &Analysis,
    sources: &[Source],
    positions: &[usize],
    winner: Option<usize>,
    game_dir: Option<&std::path::Path>,
) -> Vec<Vec<InlineScriptComparison>> {
    let Some(winning) = winner.and_then(|w| sources.get(w)) else {
        return vec![Vec::new(); sources.len()];
    };
    // Any mod's scripts can be called from the merge, the one loaded last first.
    let mut left: Vec<(&str, &std::path::Path)> = a
        .roots
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(position, root)| Some((a.name(position), root.as_deref()?)))
        .collect();
    left.extend(game_dir.map(|dir| ("Vanilla", dir)));
    let roots_for = |n: usize| -> Vec<(&str, &std::path::Path)> {
        let mut r: Vec<(&str, &std::path::Path)> = Vec::new();
        if let Some(&position) = positions.get(n)
            && let Some(Some(root)) = a.roots.get(position)
        {
            r.push((a.name(position), root.as_path()));
        }
        r.extend(game_dir.map(|dir| ("Vanilla", dir)));
        r
    };
    let other_for_winner = sources.iter().enumerate().find(|&(i, _)| Some(i) != winner).map(|(_, s)| s);
    sources
        .iter()
        .enumerate()
        .map(|(n, source)| {
            let right = roots_for(n);
            if Some(n) == winner {
                let Some(other) = other_for_winner else {
                    return Vec::new();
                };
                let ctx = inline_scripts::ObjectContext {
                    source_label: &other.label,
                    file_path: &other.file,
                    text: &other.text,
                };
                return inline_scripts::find_unmatched_scripts(ctx, &winning.text, &right, &left, &[], false);
            }
            let mut comparisons = inline_scripts::find_comparisons(&winning.text, &left, &source.text, &right);
            let ctx = inline_scripts::ObjectContext {
                source_label: &winning.label,
                file_path: &winning.file,
                text: &winning.text,
            };
            comparisons.extend(inline_scripts::find_unmatched_scripts(ctx, &source.text, &right, &left, &comparisons, true));
            comparisons
        })
        .collect()
}

/// Reads every mod's copy of overridden file `i`, and the base game's.
/// The last mod's copy is the one the game loads. Blocking.
pub(super) fn load_file_versions(a: &Analysis, i: usize, game_dir: Option<PathBuf>) -> Versions {
    let f = &a.report.files[i];
    let read = |root: &std::path::Path| {
        std::fs::read(root.join(&f.path))
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim_start_matches('\u{feff}').to_owned())
    };
    let mut sources = Vec::new();
    let mut positions = Vec::new();
    let mut missing = Vec::new();
    for &m in &f.mods {
        match a.roots[m].as_deref().and_then(read) {
            Some(text) => {
                sources.push(Source {
                    label: a.names[m].clone(),
                    file: f.path.clone(),
                    text,
                });
                positions.push(m);
            }
            None => missing.push(a.names[m].clone()),
        }
    }
    let vanilla = game_dir.as_deref().and_then(read).map(|text| Source {
        label: "Vanilla".into(),
        file: f.path.clone(),
        text,
    });
    let mods: Vec<patch::SourceMod> = f
        .mods
        .iter()
        .filter_map(|&m| Some((a.ids[m].clone(), a.names[m].clone(), a.roots[m].clone()?)))
        .collect();
    let prints = patch::file_prints(&f.path, game_dir.as_deref(), &mods);
    let winner = (!sources.is_empty()).then(|| (sources.len() - 1, conflicts::Reason::LoadOrder));
    Versions {
        item: Item::File(i),
        vanilla,
        sources,
        positions,
        prints,
        missing,
        winner,
        inline: Vec::new(),
    }
}

/// The editor's text as merge lines: only the final newline is dropped,
/// blank lines in the middle stay part of the resolution.
pub(super) fn edited_merge_lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

/// The line that stands for a folded run of `count` lines.
pub(super) fn fold_marker(count: usize) -> String {
    tnf!(
        "⋯ {count} unchanged line · click to show",
        "⋯ {count} unchanged lines · click to show",
        count = count
    )
}

/// Computes one pane's diff, blocks and highlights. Called once per key by
/// [`State::pane_data_for`], not on every redraw: `hunks` is quadratic in
/// the number of lines and a large file has hundreds of them.
pub(super) fn compute_pane_data(v: &Versions, n: usize, merge: &str, compare: Compare, ignore_spacing: bool) -> PaneData {
    let merge = edited_merge_lines(merge);
    // Source panes always show their own version. The dedicated pane after
    // them shows the live draft, so no mod's definition is hidden by it.
    let editable = n == editable_version(v);
    let lines: Vec<String> = if editable {
        merge.clone()
    } else {
        v.sources[n].text.lines().map(str::to_owned).collect()
    };
    let as_str: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut block = vec![None; lines.len()];
    let mut differs = vec![false; lines.len()];
    let mut draft_origins = Vec::new();
    if editable {
        let mut in_hunk_by_source: Vec<Vec<bool>> = Vec::with_capacity(v.sources.len());
        for other in &v.sources {
            let theirs: Vec<&str> = other.text.lines().collect();
            let mut in_hunk = vec![false; lines.len()];
            for h in hunks(&theirs, &merge, ignore_spacing) {
                for l in h.dst {
                    differs[l] = true;
                    in_hunk[l] = true;
                }
            }
            in_hunk_by_source.push(in_hunk);
        }
        let winner = v.winner.map(|(w, _)| w);
        draft_origins = (0..lines.len())
            .map(|l| {
                if !differs[l] {
                    DraftOrigin::Unchanged
                } else if let Some(w) = winner {
                    let in_winner = !in_hunk_by_source.get(w).is_some_and(|h| h[l]);
                    let in_other = in_hunk_by_source.iter().enumerate().any(|(i, h)| i != w && !h[l]);
                    if in_other && !in_winner {
                        DraftOrigin::OtherMod
                    } else if in_winner {
                        DraftOrigin::Winner
                    } else {
                        DraftOrigin::Edited
                    }
                } else if in_hunk_by_source.iter().any(|h| !h[l]) {
                    DraftOrigin::Winner
                } else {
                    DraftOrigin::Edited
                }
            })
            .collect();
    } else {
        for (k, h) in hunks(&as_str, &merge, ignore_spacing).iter().enumerate() {
            for line in h.src.clone() {
                block[line] = Some(Block { version: n, hunk: k });
                differs[line] = true;
            }
        }
    }
    let mut from_base = vec![false; lines.len()];
    let mut shared = vec![false; lines.len()];
    let base_mode = compare == Compare::Base && v.vanilla.is_some();
    if base_mode && let Some(vanilla) = &v.vanilla {
        let base: Vec<String> = vanilla.text.lines().map(str::to_owned).collect();
        for h in hunks(&as_str, &base, ignore_spacing) {
            h.src.for_each(|l| from_base[l] = true);
        }
        // Same change: every version changed a line from the base game into
        // this one. A lone brace says nothing, so it never counts.
        let changes: Vec<Vec<String>> = v
            .sources
            .iter()
            .map(|o| {
                let theirs: Vec<&str> = o.text.lines().collect();
                hunks(&theirs, &base, ignore_spacing)
                    .into_iter()
                    .flat_map(|h| theirs[h.src].iter().map(|x| x.trim_end().to_owned()).collect::<Vec<_>>())
                    .collect()
            })
            .collect();
        for (l, line) in lines.iter().enumerate().filter(|(l, _)| from_base[*l]) {
            let content = line.trim().trim_matches(['{', '}']).trim();
            shared[l] = !content.is_empty() && changes.iter().all(|c| c.iter().any(|x| x == line.trim_end()));
        }
    }
    let diff = if editable {
        Diff::default()
    } else {
        line_diff(&merge.join("\n"), &v.sources[n].text, ignore_spacing)
    };
    let base_diff = match &v.vanilla {
        Some(vanilla) if editable && base_mode => line_diff(&merge.join("\n"), &vanilla.text, ignore_spacing),
        _ => Diff::default(),
    };
    let fold_runs = if editable {
        Vec::new()
    } else {
        // What is tinted stays open, and so does what the selected
        // difference can light.
        let mut changed = if base_mode { from_base.clone() } else { differs.clone() };
        for h in &diff.hunks {
            changed[h.right.clone()].fill(true);
        }
        folding::runs(&changed)
    };
    PaneData {
        lines,
        block,
        differs,
        from_base,
        shared,
        draft_origins,
        diff,
        base_diff,
        fold_runs,
    }
}

/// The base game's version, for reference: read-only and narrower.
pub(super) fn base_pane<'a>(p: &'a Palette, vanilla: &'a Source, version: Option<&'a str>, pane: usize, width: Length) -> Element<'a, Message> {
    let rows = column(vanilla.text.lines().enumerate().map(|(k, line)| {
        row![
            text(format!("{:>3}", k + 1)).font(MONO).size(12).color(alpha(p.muted, 0.6)),
            text(line.replace('\t', "    "))
                .font(MONO)
                .size(12.5)
                .color(c(p.muted))
                .wrapping(text::Wrapping::None)
        ]
        .spacing(12)
        .height(20)
        .align_y(iced::Center)
        .into()
    }));
    container(
        column![
            container(
                row![
                    container(icon(icons::GAMES, 14, p.muted))
                        .padding([5, 7])
                        .style(move |_| surface(p.container_high, p.muted, 999.0)),
                    column![
                        text(t!("Base game")).size(14),
                        text(version.map_or_else(|| vanilla.file.clone(), |v| format!("Stellaris {v}")))
                            .font(MONO)
                            .size(11)
                            .color(c(p.muted))
                    ]
                    .spacing(2)
                    .width(Fill),
                ]
                .spacing(10)
                .align_y(iced::Center),
            )
            .padding(iced::Padding {
                top: 0.0,
                right: 14.0,
                bottom: 4.0,
                left: 20.0
            }),
            container(
                scrollable(container(rows).padding([8, 12]))
                    .id(pane_id(pane))
                    .on_scroll(move |viewport| Message::Scrolled(pane, viewport.absolute_offset().y))
                    .direction(scrollable::Direction::Both {
                        vertical: scrollable::Scrollbar::default(),
                        horizontal: scrollable::Scrollbar::default()
                    })
                    .width(Fill)
                    .height(Fill),
            )
            .width(Fill)
            .height(Fill),
        ]
        .spacing(6),
    )
    .padding([12, 0])
    .width(width)
    .height(Fill)
    .style(move |_| card(p))
    .into()
}

/// Takes diff hunk `hunk` of `other` into `merge` (Take Change).
pub(super) fn take_change(merge: &str, other: &str, hunk: usize, ignore_spacing: bool) -> Option<String> {
    let d = line_diff(merge, other, ignore_spacing);
    let h = d.hunks.get(hunk)?;
    Some(diff::take(merge, other, h))
}

/// The blocks where `src` and `dst` differ, in order, by the longest
/// common run of lines. Trailing spaces don't count; indentation does, or
/// a nested `}` would match the object's closing one. With `ignore_spacing`
/// no spacing counts.
pub fn hunks<S: AsRef<str>>(src: &[&str], dst: &[S], ignore_spacing: bool) -> Vec<Hunk> {
    let (n, m) = (src.len(), dst.len());
    // Lines are compared as small ids, so the quadratic table below does
    // integer compares instead of string compares.
    let mut ids: HashMap<Cow<str>, u32> = HashMap::new();
    let src_ids: Vec<u32> = src
        .iter()
        .map(|l| {
            let next = ids.len() as u32;
            *ids.entry(compared(l, ignore_spacing)).or_insert(next)
        })
        .collect();
    let dst_ids: Vec<u32> = dst
        .iter()
        .map(|l| {
            let next = ids.len() as u32;
            *ids.entry(compared(l.as_ref(), ignore_spacing)).or_insert(next)
        })
        .collect();
    let same = |i: usize, j: usize| src_ids[i] == dst_ids[j];
    // lcs[i * (m + 1) + j]: the longest common run of src[i..] and dst[j..].
    let w = m + 1;
    let mut lcs = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i * w + j] = if same(i, j) {
                lcs[(i + 1) * w + j + 1] + 1
            } else {
                lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    while i < n || j < m {
        if i < n && j < m && same(i, j) {
            if let Some((si, sj)) = open.take() {
                out.push(Hunk { src: si..i, dst: sj..j });
            }
            i += 1;
            j += 1;
            continue;
        }
        open.get_or_insert((i, j));
        if j < m && (i == n || lcs[i * w + j + 1] >= lcs[(i + 1) * w + j]) {
            j += 1;
        } else {
            i += 1;
        }
    }
    if let Some((si, sj)) = open {
        out.push(Hunk { src: si..n, dst: sj..m });
    }
    balance(out, src, dst, ignore_spacing)
}

/// What two lines are compared by.
pub(super) fn compared(line: &str, ignore_spacing: bool) -> Cow<'_, str> {
    if ignore_spacing {
        Cow::Owned(line.split_whitespace().collect::<Vec<_>>().join(" "))
    } else {
        Cow::Borrowed(line.trim_end())
    }
}

/// The line diff between two texts as the player has chosen to compare them.
/// Lines are compared as [`hunks`] does, so both find the same differences.
pub(super) fn line_diff(merge: &str, other: &str, ignore_spacing: bool) -> Diff {
    if ignore_spacing {
        return diff::lines(merge, other, true);
    }
    // Each line keeps its own newline: joining would lose a trailing blank line.
    let trimmed = |text: &str| text.lines().flat_map(|line| [line.trim_end(), "\n"]).collect::<String>();
    diff::lines(&trimmed(merge), &trimmed(other), false)
}

/// Widens each block until its braces balance on both sides, so a block
/// is whole objects: the diff alone would leave a block's closing `}`
/// out, since another block's `}` matches it, and adding the block would
/// then land inside the merge's next object. Blocks that come to touch
/// are joined.
pub(super) fn balance<S: AsRef<str>>(hunks: Vec<Hunk>, src: &[&str], dst: &[S], ignore_spacing: bool) -> Vec<Hunk> {
    let depth = |lines: &mut dyn Iterator<Item = &str>| -> i32 {
        lines
            .map(|l| l.split('#').next().unwrap_or(""))
            .map(|l| l.matches('{').count() as i32 - l.matches('}').count() as i32)
            .sum()
    };
    let same = |i: usize, j: usize| compared(src[i], ignore_spacing) == compared(dst[j].as_ref(), ignore_spacing);
    let mut out: Vec<Hunk> = Vec::new();
    for (k, mut h) in hunks.iter().cloned().enumerate() {
        let (next_src, next_dst) = hunks.get(k + 1).map_or((src.len(), dst.len()), |n| (n.src.start, n.dst.start));
        let (prev_src, prev_dst) = out.last().map_or((0, 0), |p| (p.src.end, p.dst.end));
        loop {
            let ds = depth(&mut src[h.src.clone()].iter().copied());
            let dd = depth(&mut dst[h.dst.clone()].iter().map(|l| l.as_ref()));
            if (ds > 0 || dd > 0) && h.src.end < next_src && h.dst.end < next_dst && same(h.src.end, h.dst.end) {
                h.src.end += 1;
                h.dst.end += 1;
            } else if (ds < 0 || dd < 0) && h.src.start > prev_src && h.dst.start > prev_dst && same(h.src.start - 1, h.dst.start - 1) {
                h.src.start -= 1;
                h.dst.start -= 1;
            } else {
                break;
            }
        }
        match out.last_mut() {
            Some(last) if last.src.end >= h.src.start && last.dst.end >= h.dst.start => {
                last.src.end = last.src.end.max(h.src.end);
                last.dst.end = last.dst.end.max(h.dst.end);
            }
            _ => out.push(h),
        }
    }
    out
}
