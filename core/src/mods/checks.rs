//! Load order checks: missing or late dependencies and mods made for an
//! older game version. Dependency handling (by mod name, dependencies first)
//! follows Irony Mod Manager's `ModService`
//! (MIT, © 2020 Mario, https://github.com/bcssov/IronyModManager).
//! Fuzzy dependency matching, Tarjan cycle detection, and minimal-movement
//! dependency fixing are adapted from Codex: Stellaris
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::{BTreeSet, HashMap, HashSet};

use super::Mod;
use crate::merge::patch;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
}

/// Whether a Workshop required item is missing or installed but disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequirementState {
    Missing,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub severity: Severity,
    pub message: String,
    /// The issue is fixed by sorting by dependencies.
    pub fixed_by_sorting: bool,
    /// The Workshop required item it's about, by id, and whether it's
    /// missing or disabled. This is what the UI acts on, so it doesn't
    /// have to read the (translated) message.
    pub requirement: Option<(u64, RequirementState)>,
    /// The issue is a game-version mismatch that the player can mark as fine.
    pub outdated: bool,
}

/// Whether a descriptor's `supported_version` (`v4.5.*`, `4.*`, `v4.5*`,
/// `*`, `v4.4.6`…) covers the game version (`v4.5.3`). Like the launcher,
/// only major and minor versions count.
pub fn version_matches(supported: &str, game: &str) -> bool {
    let parts = |s: &str| s.trim().trim_start_matches(['v', 'V']).split('.').map(str::to_owned).collect::<Vec<_>>();
    let (supported, game) = (parts(supported), parts(game));
    for i in 0..2 {
        let Some(want) = supported.get(i) else { return true };
        if want.starts_with('*') || want.is_empty() {
            return true;
        }
        let have = game.get(i).map_or("", String::as_str);
        if let Some(prefix) = want.strip_suffix('*') {
            return have.starts_with(prefix);
        }
        if want != have {
            return false;
        }
    }
    true
}

/// How a `.mod` dependency name matched an installed mod title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepMatchKind {
    Exact,
    Normalized,
    Jaccard,
}

/// Strategy used by [`plan_dependency_fix`] to resolve late dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixStrategy {
    Minimal,
    MoveRequirementsUp,
    MoveDependentsDown,
}

/// One mod movement planned by [`plan_dependency_fix`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyMove {
    pub mod_index: usize,
    pub from_pos: usize,
    pub to_pos: usize,
    pub anchor_index: usize,
    pub match_kind: DepMatchKind,
}

/// Result of planning a minimal-movement dependency fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyFixPlan {
    pub strategy_used: FixStrategy,
    pub order: Vec<usize>,
    pub moves: Vec<DependencyMove>,
    pub initial_late: usize,
    pub remaining_late: usize,
    pub cycles: Vec<Vec<usize>>,
}

const GENERIC_DEP_TOKENS: &[&str] = &[
    "mod",
    "mods",
    "patch",
    "patches",
    "fix",
    "fixes",
    "addon",
    "addons",
    "dlc",
    "version",
    "for",
    "and",
    "the",
    "of",
    "in",
    "to",
    "a",
    "an",
    "with",
    "edition",
    "stellaris",
];

fn strip_quotes_ws(value: &str) -> &str {
    value.trim().trim_matches(|c| c == '"' || c == '\'').trim()
}

fn strip_trailing_bracket(text: &str) -> Option<&str> {
    let trimmed = text.trim_end();
    if let Some(rest) = trimmed.strip_suffix(']') {
        let open = rest.rfind('[')?;
        return Some(rest[..open].trim_end());
    }
    if let Some(rest) = trimmed.strip_suffix(')') {
        let open = rest.rfind('(')?;
        return Some(rest[..open].trim_end());
    }
    None
}

fn is_version_token(tok: &str) -> bool {
    let t = tok.strip_prefix(['v', 'V']).unwrap_or(tok);
    let mut chars = t.chars();
    let Some(first) = chars.next() else { return false };
    first.is_ascii_digit() && t.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '*' || c == '+')
}

fn strip_trailing_version(text: &str) -> Option<&str> {
    let mut end = text.trim_end();
    let mut saw_suffix = false;
    loop {
        let trimmed = end.trim_end();
        let (head, last) = match trimmed.rfind(char::is_whitespace) {
            Some(at) => (trimmed[..at].trim_end(), &trimmed[at + 1..]),
            None => ("", trimmed),
        };
        let last_lc = last.to_ascii_lowercase();
        if matches!(last_lc.as_str(), "playable" | "wip" | "hotfix" | "update" | "updated" | "edition" | "beta") {
            end = head;
            saw_suffix = true;
            continue;
        }
        if is_version_token(last) {
            let trimmed_head = head.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '—' | ':' | '|'));
            return Some(trimmed_head);
        }
        if saw_suffix {
            return None;
        }
        return None;
    }
}

/// Normalizes a mod title for fuzzy dependency matching by stripping trailing
/// bracket/paren tags and version suffixes and collapsing punctuation.
pub fn normalize_mod_name(value: &str) -> String {
    let mut text = strip_quotes_ws(value);
    loop {
        let next = strip_trailing_bracket(text).or_else(|| strip_trailing_version(text));
        match next {
            Some(s) if s != text => text = s,
            _ => break,
        }
    }
    let mut out = String::new();
    let mut need_space = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if need_space && !out.is_empty() {
                out.push(' ');
            }
            out.push(ch.to_ascii_lowercase());
            need_space = false;
        } else {
            need_space = true;
        }
    }
    out
}

/// Matches `dep_name` against `(name, index)` pairs using 3-tier resolution:
/// exact case-insensitive, normalized title, and token Jaccard (>= 0.65).
pub fn match_dependency_name(dep_name: &str, candidates: &[(&str, usize)]) -> Option<(DepMatchKind, Vec<usize>)> {
    let cleaned = strip_quotes_ws(dep_name);
    if cleaned.is_empty() {
        return None;
    }
    let dep_lc = cleaned.to_lowercase();
    let mut exact = Vec::new();
    for &(name, idx) in candidates {
        if strip_quotes_ws(name).to_lowercase() == dep_lc && !exact.contains(&idx) {
            exact.push(idx);
        }
    }
    if !exact.is_empty() {
        return Some((DepMatchKind::Exact, exact));
    }

    let dep_norm = normalize_mod_name(cleaned);
    if dep_norm.is_empty() {
        return None;
    }
    let mut norm_groups: HashMap<String, Vec<usize>> = HashMap::new();
    for &(name, idx) in candidates {
        let n = normalize_mod_name(name);
        if !n.is_empty() {
            let list = norm_groups.entry(n).or_default();
            if !list.contains(&idx) {
                list.push(idx);
            }
        }
    }
    if let Some(hits) = norm_groups.remove(&dep_norm) {
        return Some((DepMatchKind::Normalized, hits));
    }

    let dep_tokens: HashSet<&str> = dep_norm.split_whitespace().collect();
    let mut keys: Vec<&String> = norm_groups.keys().collect();
    keys.sort();
    let mut best_score = 0.0f64;
    let mut best_ids: Option<Vec<usize>> = None;
    for cand_norm in keys {
        let cand_tokens: HashSet<&str> = cand_norm.split_whitespace().collect();
        let inter_count = dep_tokens.intersection(&cand_tokens).count();
        if inter_count == 0 {
            continue;
        }
        let has_specific = dep_tokens.intersection(&cand_tokens).any(|t| !GENERIC_DEP_TOKENS.contains(t));
        if inter_count < 2 && !has_specific {
            continue;
        }
        let union_count = dep_tokens.union(&cand_tokens).count();
        let score = inter_count as f64 / union_count as f64;
        if score >= 0.65 && score > best_score {
            best_score = score;
            best_ids = norm_groups.get(cand_norm).cloned();
        }
    }
    best_ids.map(|ids| (DepMatchKind::Jaccard, ids))
}

/// Matches `dep_name` against `names`, returning all matching indices.
pub fn match_dependency_indices(dep_name: &str, names: &[String]) -> Vec<usize> {
    let candidates: Vec<(&str, usize)> = names.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
    match_dependency_name(dep_name, &candidates).map_or_else(Vec::new, |(_, ids)| ids)
}

fn mod_candidates(mods: &[Mod]) -> Vec<(&str, usize)> {
    // Enabled copies first so frozen disabled twins never shadow active mods.
    let mut ordered: Vec<(&str, usize)> = mods
        .iter()
        .enumerate()
        .filter(|(_, m)| m.load_position.is_some())
        .map(|(i, m)| (m.descriptor.name.as_str(), i))
        .collect();
    ordered.extend(
        mods.iter()
            .enumerate()
            .filter(|(_, m)| m.load_position.is_none())
            .map(|(i, m)| (m.descriptor.name.as_str(), i)),
    );
    ordered
}

fn pick_preferred(mods: &[Mod], hits: &[usize]) -> Option<usize> {
    hits.iter()
        .copied()
        .find(|&i| mods[i].load_position.is_some())
        .or_else(|| hits.first().copied())
}

/// The mods `i` names as dependencies or Workshop required items, among
/// the installed ones.
pub fn dependencies_of(mods: &[Mod], i: usize) -> Vec<usize> {
    let (candidates, steam_ids) = (mod_candidates(mods), by_steam_id(mods));
    let deps = mods[i]
        .descriptor
        .dependencies
        .iter()
        .filter_map(|d| match_dependency_name(d, &candidates).and_then(|(_, hits)| pick_preferred(mods, &hits)));
    let required = mods[i].requires.iter().filter_map(|r| steam_ids.get(&r.steam_id).copied());
    let mut all: Vec<usize> = deps.chain(required).filter(|&d| d != i).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Installed mods by Workshop id.
fn by_steam_id(mods: &[Mod]) -> HashMap<u64, usize> {
    let mut found = HashMap::new();
    for (i, m) in mods.iter().enumerate() {
        if let Some(id) = m.descriptor.remote_file_id {
            prefer_enabled(&mut found, id, i, mods);
        }
    }
    found
}

/// Adds `i` under `key`, keeping the enabled copy when two mods share it.
fn prefer_enabled<K: std::hash::Hash + Eq>(found: &mut HashMap<K, usize>, key: K, i: usize, mods: &[Mod]) {
    match found.entry(key) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(i);
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
            if mods[i].load_position.is_some() && mods[*slot.get()].load_position.is_none() {
                slot.insert(i);
            }
        }
    }
}

/// Issues per mod index (without Workshop metadata signals).
pub fn check(mods: &[Mod], enabled: &[usize], game_version: Option<&str>) -> HashMap<usize, Vec<Issue>> {
    check_with_signals(mods, enabled, game_version, &HashMap::new())
}

/// Issues per mod index, incorporating cached Steam Workshop signals
/// (delisted items, author deprecation warnings, and version confirmations).
pub fn check_with_signals(
    mods: &[Mod],
    enabled: &[usize],
    game_version: Option<&str>,
    signals: &HashMap<u64, super::workshop_signals::Signal>,
) -> HashMap<usize, Vec<Issue>> {
    check_with_signals_and_fine(mods, enabled, game_version, signals, &std::collections::BTreeMap::new())
}

/// Issues per mod index, incorporating cached Steam Workshop signals and
/// mods the player marked as fine for the current game major.minor version.
pub fn check_with_signals_and_fine(
    mods: &[Mod],
    enabled: &[usize],
    game_version: Option<&str>,
    signals: &HashMap<u64, super::workshop_signals::Signal>,
    fine_for_game: &std::collections::BTreeMap<String, String>,
) -> HashMap<usize, Vec<Issue>> {
    let candidates = mod_candidates(mods);
    let position: HashMap<usize, usize> = enabled.iter().enumerate().map(|(p, &i)| (i, p)).collect();
    let mut issues: HashMap<usize, Vec<Issue>> = HashMap::new();
    let mut add = |i: usize, severity, message: String, fixed_by_sorting, requirement, outdated| {
        issues.entry(i).or_default().push(Issue {
            severity,
            message,
            fixed_by_sorting,
            requirement,
            outdated,
        })
    };

    // Mods found loading before a mod that needs them.
    let mut late = std::collections::HashSet::new();
    for (p, &i) in enabled.iter().enumerate() {
        for dep in &mods[i].descriptor.dependencies {
            let matched = match_dependency_name(dep, &candidates).and_then(|(_, hits)| {
                hits.iter()
                    .copied()
                    .find(|&id| id != i && position.contains_key(&id))
                    .or_else(|| hits.iter().copied().find(|&id| id != i))
            });
            match matched {
                // Mods also list optional compatibility targets here, so a
                // missing dependency isn't necessarily a problem.
                None => add(
                    i,
                    Severity::Info,
                    tf!("Lists “{name}” as a dependency, but it isn't installed (it may be optional)", name = dep),
                    false,
                    None,
                    false,
                ),
                Some(d) => match position.get(&d) {
                    None => add(
                        i,
                        Severity::Info,
                        tf!("Lists “{name}” as a dependency, but it's disabled (it may be optional)", name = dep),
                        false,
                        None,
                        false,
                    ),
                    Some(&dp) if dp > p => {
                        late.insert((i, d));
                        add(i, Severity::Warning, tf!("Should load after “{name}”", name = dep), true, None, false);
                    }
                    _ => {}
                },
            }
        }
    }
    // Workshop required items aren't optional, unlike dependencies.
    let steam_ids = by_steam_id(mods);
    for (p, &i) in enabled.iter().enumerate() {
        for r in &mods[i].requires {
            match steam_ids.get(&r.steam_id) {
                None => add(
                    i,
                    Severity::Warning,
                    tf!("Requires “{name}” from the Workshop, which isn't installed", name = &r.name),
                    false,
                    Some((r.steam_id, RequirementState::Missing)),
                    false,
                ),
                Some(d) => match position.get(d) {
                    None => add(
                        i,
                        Severity::Warning,
                        tf!("Requires “{name}”, which is disabled", name = &r.name),
                        false,
                        Some((r.steam_id, RequirementState::Disabled)),
                        false,
                    ),
                    // Said once, if it's also a dependency by name.
                    Some(&dp) if dp > p && late.insert((i, *d)) => add(
                        i,
                        Severity::Warning,
                        tf!("Should load after “{name}”", name = mods[*d].descriptor.name.trim()),
                        true,
                        None,
                        false,
                    ),
                    _ => {}
                },
            }
        }
    }
    for (i, m) in mods.iter().enumerate() {
        let steam_id = super::collections::steam_id_of(&m.id).or(m.descriptor.remote_file_id);
        let signal = steam_id.and_then(|id| signals.get(&id));
        if let Some(sig) = signal {
            if sig.delisted {
                add(i, Severity::Warning, t!("Removed or hidden from Steam Workshop (delisted)"), false, None, false);
            }
            if let Some(warn) = &sig.author_warning {
                add(
                    i,
                    Severity::Warning,
                    tf!("Author deprecation notice on Workshop: {snippet}", snippet = warn),
                    false,
                    None,
                    false,
                );
            }
        }
        if let Some(game) = game_version {
            let supported = m.descriptor.game_version();
            let game_mm = super::game_update::major_minor(game);
            let marked_fine = !game_mm.is_empty() && fine_for_game.get(&m.id).is_some_and(|v| *v == game_mm);
            if !marked_fine && !supported.is_empty() && !version_matches(supported, game) {
                let message = match signal.and_then(|s| s.confirmed_for_game.as_deref()) {
                    Some(token) => tf!(
                        "Made for Stellaris {supported}; you have {installed}. Author confirmed compatibility with {token} on Workshop.",
                        supported = supported,
                        installed = game,
                        token = token
                    ),
                    None => tf!(
                        "Made for Stellaris {supported}; you have {installed}. It may still work.",
                        supported = supported,
                        installed = game
                    ),
                };
                add(i, Severity::Info, message, false, None, true);
            }
        }
    }
    issues
}

/// `enabled` reordered so every mod comes after the enabled mods it
/// depends on, otherwise keeping the current order.
pub fn sort_by_dependencies(mods: &[Mod], enabled: &[usize]) -> Vec<usize> {
    sort_by_dependencies_except(mods, enabled, &std::collections::HashSet::new())
}

/// Like [`sort_by_dependencies`], except mods in `locked` are never pulled
/// earlier to satisfy another mod's dependencies or requirements (though a
/// locked mod's own unlocked dependencies still load before it).
pub fn sort_by_dependencies_except(mods: &[Mod], enabled: &[usize], locked: &std::collections::HashSet<usize>) -> Vec<usize> {
    let candidates = mod_candidates(mods);
    let steam_ids = by_steam_id(mods);
    let is_enabled: std::collections::HashSet<usize> = enabled.iter().copied().collect();
    let mut placed = Vec::with_capacity(enabled.len());
    let mut state: HashMap<usize, bool> = HashMap::new(); // false = visiting, true = placed

    struct Lookup<'a> {
        candidates: &'a [(&'a str, usize)],
        steam_ids: &'a HashMap<u64, usize>,
        is_enabled: &'a std::collections::HashSet<usize>,
        locked: &'a std::collections::HashSet<usize>,
    }
    fn visit(i: usize, mods: &[Mod], by: &Lookup, state: &mut HashMap<usize, bool>, placed: &mut Vec<usize>) {
        if state.contains_key(&i) {
            return; // placed already, or a dependency cycle
        }
        state.insert(i, false);
        let deps = mods[i].descriptor.dependencies.iter().filter_map(|dep| {
            let (_, hits) = match_dependency_name(dep, by.candidates)?;
            hits.into_iter().find(|&id| id != i && by.is_enabled.contains(&id))
        });
        let required = mods[i].requires.iter().filter_map(|r| by.steam_ids.get(&r.steam_id).copied());
        for d in deps.chain(required) {
            if by.is_enabled.contains(&d) && !by.locked.contains(&d) {
                visit(d, mods, by, state, placed);
            }
        }
        state.insert(i, true);
        placed.push(i);
    }
    let by = Lookup {
        candidates: &candidates,
        steam_ids: &steam_ids,
        is_enabled: &is_enabled,
        locked,
    };
    for &i in enabled {
        visit(i, mods, &by, &mut state, &mut placed);
    }
    placed
}

/// Finds strongly connected components of size >= 2 (dependency cycles) using
/// Tarjan's algorithm over `(requirement -> dependent)` edges.
pub fn find_cycles(nodes: &[usize], adj: &HashMap<usize, Vec<usize>>) -> Vec<Vec<usize>> {
    struct Tarjan<'a> {
        adj: &'a HashMap<usize, Vec<usize>>,
        next_index: usize,
        indices: HashMap<usize, usize>,
        lowlink: HashMap<usize, usize>,
        stack: Vec<usize>,
        on_stack: HashSet<usize>,
        cycles: Vec<Vec<usize>>,
    }
    impl Tarjan<'_> {
        fn visit(&mut self, node: usize) {
            self.indices.insert(node, self.next_index);
            self.lowlink.insert(node, self.next_index);
            self.next_index += 1;
            self.stack.push(node);
            self.on_stack.insert(node);
            if let Some(neighbors) = self.adj.get(&node) {
                for &nxt in neighbors {
                    if !self.indices.contains_key(&nxt) {
                        self.visit(nxt);
                        let low = self.lowlink[&node].min(self.lowlink[&nxt]);
                        self.lowlink.insert(node, low);
                    } else if self.on_stack.contains(&nxt) {
                        let low = self.lowlink[&node].min(self.indices[&nxt]);
                        self.lowlink.insert(node, low);
                    }
                }
            }
            if self.lowlink[&node] == self.indices[&node] {
                let mut comp = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack.remove(&w);
                    comp.push(w);
                    if w == node {
                        break;
                    }
                }
                if comp.len() > 1 {
                    comp.reverse();
                    self.cycles.push(comp);
                }
            }
        }
    }
    let mut t = Tarjan {
        adj,
        next_index: 0,
        indices: HashMap::new(),
        lowlink: HashMap::new(),
        stack: Vec::new(),
        on_stack: HashSet::new(),
        cycles: Vec::new(),
    };
    for &n in nodes {
        if !t.indices.contains_key(&n) {
            t.visit(n);
        }
    }
    t.cycles
}

#[derive(Debug, Clone)]
struct ResolvedDep {
    dependent: usize,
    match_kind: DepMatchKind,
    matches: Vec<usize>,
}

fn count_late(order: &[usize], deps: &[ResolvedDep]) -> usize {
    let pos: HashMap<usize, usize> = order.iter().enumerate().map(|(p, &m)| (m, p)).collect();
    deps.iter()
        .filter(|d| {
            d.matches
                .iter()
                .filter_map(|m| pos.get(m).copied())
                .min()
                .is_some_and(|min_req| min_req > pos[&d.dependent])
        })
        .count()
}

fn run_fix_strategy(
    mods: &[Mod],
    baseline: &[usize],
    all_deps: &[ResolvedDep],
    acyclic_deps: &[ResolvedDep],
    strategy: FixStrategy,
) -> (Vec<usize>, Vec<DependencyMove>, usize) {
    let is_patch = |i: usize| patch::is_patch(&mods[i].id);
    let mut order: Vec<usize> = baseline.iter().copied().filter(|&i| !is_patch(i)).collect();
    let patches: Vec<usize> = baseline.iter().copied().filter(|&i| is_patch(i)).collect();
    let non_patch_limit = order.len();
    order.extend(patches);

    let mut meta: HashMap<usize, (usize, DepMatchKind)> = HashMap::new();
    let max_passes = order.len() + 1;
    for _ in 0..max_passes {
        let mut changed = false;
        let snapshot = order.clone();
        match strategy {
            FixStrategy::MoveDependentsDown => {
                for dep_mod in snapshot {
                    if is_patch(dep_mod) {
                        continue;
                    }
                    let pos: HashMap<usize, usize> = order.iter().enumerate().map(|(p, &m)| (m, p)).collect();
                    let cur_idx = pos[&dep_mod];
                    let mut best: Option<(usize, usize, DepMatchKind)> = None;
                    for d in acyclic_deps.iter().filter(|d| d.dependent == dep_mod) {
                        let Some(earliest) = d.matches.iter().filter_map(|m| pos.get(m).copied()).min() else {
                            continue;
                        };
                        if earliest > cur_idx && best.is_none_or(|(b, _, _)| earliest > b) {
                            best = Some((earliest, order[earliest], d.match_kind));
                        }
                    }
                    let Some((anchor_idx, anchor_mod, kind)) = best else { continue };
                    let target = anchor_idx.min(non_patch_limit.saturating_sub(1));
                    if target <= cur_idx {
                        continue;
                    }
                    order.remove(cur_idx);
                    order.insert(target, dep_mod);
                    meta.insert(dep_mod, (anchor_mod, kind));
                    changed = true;
                }
            }
            FixStrategy::MoveRequirementsUp | FixStrategy::Minimal => {
                for req_mod in snapshot {
                    if is_patch(req_mod) {
                        continue;
                    }
                    let pos: HashMap<usize, usize> = order.iter().enumerate().map(|(p, &m)| (m, p)).collect();
                    let cur_idx = pos[&req_mod];
                    let mut best: Option<(usize, usize, DepMatchKind)> = None;
                    for d in acyclic_deps {
                        if d.matches.first() != Some(&req_mod) {
                            continue;
                        }
                        let Some(earliest_req) = d.matches.iter().filter_map(|m| pos.get(m).copied()).min() else {
                            continue;
                        };
                        let dep_idx = pos[&d.dependent];
                        if earliest_req > dep_idx && best.is_none_or(|(b, _, _)| dep_idx < b) {
                            best = Some((dep_idx, d.dependent, d.match_kind));
                        }
                    }
                    let Some((target, anchor_mod, kind)) = best else { continue };
                    if target >= cur_idx {
                        continue;
                    }
                    order.remove(cur_idx);
                    order.insert(target, req_mod);
                    meta.insert(req_mod, (anchor_mod, kind));
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let from_pos: HashMap<usize, usize> = baseline.iter().enumerate().map(|(p, &m)| (m, p)).collect();
    let moves = order
        .iter()
        .enumerate()
        .filter_map(|(to_pos, &idx)| {
            let &(anchor_index, match_kind) = meta.get(&idx)?;
            let from = from_pos[&idx];
            (from != to_pos).then_some(DependencyMove {
                mod_index: idx,
                from_pos: from,
                to_pos,
                anchor_index,
                match_kind,
            })
        })
        .collect();
    let remaining_late = count_late(&order, all_deps);
    (order, moves, remaining_late)
}

/// Computes a cycle-aware minimal-movement dependency fix plan, keeping
/// merged patch mods pinned last.
pub fn plan_dependency_fix(mods: &[Mod], enabled: &[usize], strategy: FixStrategy) -> DependencyFixPlan {
    let enabled_set: HashSet<usize> = enabled.iter().copied().collect();
    let enabled_candidates: Vec<(&str, usize)> = enabled.iter().map(|&i| (mods[i].descriptor.name.as_str(), i)).collect();
    let steam_ids = by_steam_id(mods);

    let mut all_deps = Vec::new();
    let mut adj: HashMap<usize, Vec<usize>> = HashMap::new();
    for &dep_mod in enabled {
        for dep_name in &mods[dep_mod].descriptor.dependencies {
            let Some((kind, hits)) = match_dependency_name(dep_name, &enabled_candidates) else {
                continue;
            };
            let active: Vec<usize> = hits.into_iter().filter(|&id| id != dep_mod && enabled_set.contains(&id)).collect();
            if active.is_empty() {
                continue;
            }
            for &req in &active {
                adj.entry(req).or_default().push(dep_mod);
            }
            all_deps.push(ResolvedDep {
                dependent: dep_mod,
                match_kind: kind,
                matches: active,
            });
        }
        for req in &mods[dep_mod].requires {
            if let Some(&req_mod) = steam_ids.get(&req.steam_id)
                && req_mod != dep_mod
                && enabled_set.contains(&req_mod)
            {
                adj.entry(req_mod).or_default().push(dep_mod);
                all_deps.push(ResolvedDep {
                    dependent: dep_mod,
                    match_kind: DepMatchKind::Exact,
                    matches: vec![req_mod],
                });
            }
        }
    }

    let cycles = find_cycles(enabled, &adj);
    let mut cyclic_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
    for comp in &cycles {
        let comp_set: HashSet<usize> = comp.iter().copied().collect();
        for &u in comp {
            if let Some(vs) = adj.get(&u) {
                for &v in vs {
                    if comp_set.contains(&v) {
                        cyclic_edges.insert((u, v));
                    }
                }
            }
        }
    }
    let acyclic_deps: Vec<ResolvedDep> = all_deps
        .iter()
        .filter_map(|d| {
            let non_cyclic: Vec<usize> = d.matches.iter().copied().filter(|&req| !cyclic_edges.contains(&(req, d.dependent))).collect();
            (!non_cyclic.is_empty()).then_some(ResolvedDep {
                dependent: d.dependent,
                match_kind: d.match_kind,
                matches: non_cyclic,
            })
        })
        .collect();
    let initial_late = count_late(enabled, &all_deps);

    let (strategy_used, order, moves, remaining_late) = match strategy {
        FixStrategy::Minimal => {
            let (up_order, up_moves, up_late) = run_fix_strategy(mods, enabled, &all_deps, &acyclic_deps, FixStrategy::MoveRequirementsUp);
            let (dn_order, dn_moves, dn_late) = run_fix_strategy(mods, enabled, &all_deps, &acyclic_deps, FixStrategy::MoveDependentsDown);
            if (up_late, up_moves.len()) <= (dn_late, dn_moves.len()) {
                (FixStrategy::MoveRequirementsUp, up_order, up_moves, up_late)
            } else {
                (FixStrategy::MoveDependentsDown, dn_order, dn_moves, dn_late)
            }
        }
        other => {
            let (ord, mv, late) = run_fix_strategy(mods, enabled, &all_deps, &acyclic_deps, other);
            (other, ord, mv, late)
        }
    };

    DependencyFixPlan {
        strategy_used,
        order,
        moves,
        initial_late,
        remaining_late,
        cycles,
    }
}

/// `enabled` in alphabetical order by name, ignoring case, except that
/// every mod still comes after the enabled mods it depends on: those are
/// moved up to just before the first mod needing them.
pub fn sort_alphabetically(mods: &[Mod], enabled: &[usize]) -> Vec<usize> {
    let mut order = enabled.to_vec();
    order.sort_by_cached_key(|&i| (mods[i].descriptor.name.to_lowercase(), mods[i].id.clone()));
    sort_by_dependencies(mods, &order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::{Descriptor, Source};

    fn m(name: &str, deps: &[&str], version: &str) -> Mod {
        Mod {
            id: format!("mod/{name}.mod"),
            descriptor: Descriptor {
                name: name.into(),
                dependencies: deps.iter().map(|s| s.to_string()).collect(),
                supported_version: version.into(),
                ..Default::default()
            },
            content: None,
            source: Source::Local,
            load_position: None,
            error: None,
            steam: None,
            requires: Vec::new(),
        }
    }

    #[test]
    fn matches_versions_like_the_launcher() {
        for ok in ["v4.5.*", "4.5.*", "v4.*", "v4.*.*", "*", "v4.5*", "v4.5.0", "v4.5.3", "4"] {
            assert!(version_matches(ok, "v4.5.3"), "{ok}");
        }
        for old in ["v4.4.*", "v4.3.*", "3.*.*", "4.2.*", "v4.4.6", "v4.1.*"] {
            assert!(!version_matches(old, "v4.5.3"), "{old}");
        }
    }

    #[test]
    fn finds_dependency_problems_and_sorts() {
        let mods = vec![
            m("Patch", &["UI Overhaul Dynamic", "Base"], "v4.5.*"),
            m("ui overhaul dynamic", &[], "v4.3.*"),
            m("Base", &["Missing Mod"], "*"),
            m("Off", &[], "v4.5.*"),
            m("Needs Off", &["off"], ""),
        ];
        let enabled = [0, 1, 2, 4];
        let issues = check(&mods, &enabled, Some("v4.5.3"));
        let messages = |i: usize| {
            issues
                .get(&i)
                .map(|v| v.iter().map(|x| x.message.as_str()).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        assert_eq!(messages(0), ["Should load after “UI Overhaul Dynamic”", "Should load after “Base”"]);
        assert_eq!(
            messages(2),
            ["Lists “Missing Mod” as a dependency, but it isn't installed (it may be optional)"]
        );
        assert_eq!(messages(4), ["Lists “off” as a dependency, but it's disabled (it may be optional)"]);
        assert_eq!(issues[&2][0].severity, Severity::Info);
        assert_eq!(issues[&1][0].severity, Severity::Info);
        assert!(issues[&0].iter().all(|i| i.fixed_by_sorting));

        let sorted = sort_by_dependencies(&mods, &enabled);
        assert_eq!(sorted, [1, 2, 0, 4]);
        assert!(!check(&mods, &sorted, None).contains_key(&0), "sorting fixes the order issues");
    }

    #[test]
    fn follows_a_frozen_duplicates_enabled_copy() {
        // A frozen copy keeps the original's name, and is disabled.
        let mut mods = vec![m("Base", &[], ""), m("Frozen Base", &[], ""), m("Needs Base", &["Base"], "")];
        mods[0].load_position = Some(0);
        mods[1].descriptor.name = "Base".into();
        mods[2].load_position = Some(1);

        assert_eq!(dependencies_of(&mods, 2), [0], "the enabled copy, not the frozen twin");
        let issues = check(&mods, &[0, 2], None);
        assert!(
            issues.get(&2).is_none_or(Vec::is_empty),
            "the dependency isn't reported as disabled: {:?}",
            issues.get(&2)
        );
    }

    #[test]
    fn checks_workshop_requirements() {
        let required = |id: u64, name: &str| crate::mods::Required {
            steam_id: id,
            name: name.into(),
        };
        let mut mods = vec![m("Patch", &["Base"], ""), m("Base", &[], ""), m("Other", &[], ""), m("Off", &[], "")];
        mods[1].descriptor.remote_file_id = Some(1);
        mods[2].descriptor.remote_file_id = Some(2);
        mods[3].descriptor.remote_file_id = Some(3);
        mods[0].requires = vec![required(1, "Base"), required(2, "Other on Steam"), required(3, "Off"), required(9, "Gone")];
        let enabled = [0, 1, 2];
        let issues = check(&mods, &enabled, None);
        let messages: Vec<&str> = issues[&0].iter().map(|x| x.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "Should load after “Base”",
                "Should load after “Other”",
                "Requires “Off”, which is disabled",
                "Requires “Gone” from the Workshop, which isn't installed"
            ]
        );
        assert!(issues[&0].iter().all(|x| x.severity == Severity::Warning));
        assert_eq!(sort_by_dependencies(&mods, &enabled), [1, 2, 0], "required items load first");
    }

    #[test]
    fn sorts_alphabetically_after_dependencies() {
        let mods = vec![
            m("zeta", &[], ""),
            m("Alpha Patch", &["Zeta", "Mid"], ""),
            m("!First", &[], ""),
            m("Mid", &[], ""),
            m("beta", &[], ""),
            m("Off", &[], ""),
        ];
        let names = |order: Vec<usize>| order.into_iter().map(|i| mods[i].descriptor.name.as_str()).collect::<Vec<_>>();
        assert_eq!(
            names(sort_alphabetically(&mods, &[0, 1, 2, 3, 4])),
            ["!First", "zeta", "Mid", "Alpha Patch", "beta"]
        );
    }

    #[test]
    fn sorting_survives_cycles() {
        let mods = vec![m("A", &["B"], ""), m("B", &["A"], "")];
        let mut sorted = sort_by_dependencies(&mods, &[0, 1]);
        sorted.sort();
        assert_eq!(sorted, [0, 1]);
    }

    #[test]
    fn sort_by_dependencies_except_keeps_locked_mods_in_place() {
        let required = |id: u64, name: &str| crate::mods::Required {
            steam_id: id,
            name: name.into(),
        };
        let mut a = m("A", &["UnlockedDep"], "");
        a.requires = vec![required(10, "Locked")];
        let mut locked_mod = m("Locked", &["LockedDep"], "");
        locked_mod.descriptor.remote_file_id = Some(10);
        let unlocked_dep = m("UnlockedDep", &[], "");
        let locked_dep = m("LockedDep", &[], "");

        let mods = vec![a, locked_mod, unlocked_dep, locked_dep];
        let enabled = [0, 1, 2, 3];
        let locked = [1usize].into_iter().collect();

        // `A` pulls `UnlockedDep` before it, does NOT pull `Locked` earlier,
        // and `Locked` still pulls its own unlocked `LockedDep` before it.
        assert_eq!(sort_by_dependencies_except(&mods, &enabled, &locked), [2, 0, 3, 1]);
    }

    #[test]
    fn fuzzy_matches_version_tagged_and_jaccard_dependencies() {
        let candidates = [
            ("Gigastructural Engineering & More (4.6)", 0usize),
            ("UI Overhaul Dynamic [4.6.*]", 1),
            ("Planetary Diversity - Exotic Worlds", 2),
        ];
        assert_eq!(
            match_dependency_name("Gigastructural Engineering & More", &candidates),
            Some((DepMatchKind::Normalized, vec![0]))
        );
        assert_eq!(
            match_dependency_name("UI Overhaul Dynamic", &candidates),
            Some((DepMatchKind::Normalized, vec![1]))
        );
        assert_eq!(
            match_dependency_name("Planetary Diversity Exotic Worlds Patch", &candidates),
            Some((DepMatchKind::Jaccard, vec![2]))
        );
        assert_eq!(match_dependency_name("Totally Unrelated Stellaris Mod", &candidates), None);
    }

    #[test]
    fn minimal_dep_fix_picks_fewer_moves_and_reports_cycles() {
        let mods = vec![m("Patch", &["Base"], ""), m("M1", &[], ""), m("M2", &[], ""), m("Base", &[], "")];
        let plan = plan_dependency_fix(&mods, &[0, 1, 2, 3], FixStrategy::Minimal);
        assert_eq!(plan.initial_late, 1);
        assert_eq!(plan.remaining_late, 0);
        assert_eq!(plan.moves.len(), 1);
        assert!(plan.cycles.is_empty());

        let cyclic = vec![m("A", &["B"], ""), m("B", &["A"], "")];
        let cyc_plan = plan_dependency_fix(&cyclic, &[0, 1], FixStrategy::Minimal);
        assert_eq!(cyc_plan.cycles.len(), 1);
    }

    #[test]
    fn check_with_signals_reports_delisted_deprecated_and_confirmed() {
        let mut delisted_mod = m("Delisted", &[], "4.6.*");
        delisted_mod.id = "mod/ugc_101.mod".into();
        let mut deprecated_mod = m("Deprecated", &[], "4.6.*");
        deprecated_mod.id = "mod/ugc_102.mod".into();
        let mut confirmed_mod = m("OldDesc", &[], "4.4.*");
        confirmed_mod.id = "mod/ugc_103.mod".into();

        let signals = HashMap::from([
            (
                101,
                super::super::workshop_signals::Signal {
                    delisted: true,
                    ..Default::default()
                },
            ),
            (
                102,
                super::super::workshop_signals::Signal {
                    author_warning: Some("OBSOLETE - use v2".into()),
                    ..Default::default()
                },
            ),
            (
                103,
                super::super::workshop_signals::Signal {
                    confirmed_for_game: Some("4.6".into()),
                    ..Default::default()
                },
            ),
        ]);

        let issues = check_with_signals(&[delisted_mod, deprecated_mod, confirmed_mod], &[0, 1, 2], Some("v4.6.2"), &signals);
        assert!(issues[&0].iter().any(|i| i.severity == Severity::Warning && i.message.contains("delisted")));
        assert!(issues[&1].iter().any(|i| i.severity == Severity::Warning && i.message.contains("OBSOLETE")));
        assert!(
            issues[&2]
                .iter()
                .any(|i| i.severity == Severity::Info && i.outdated && i.message.contains("4.6") && i.message.contains("confirmed"))
        );
    }

    #[test]
    fn check_with_signals_and_fine_suppresses_outdated_for_matching_game_minor() {
        let mut old_mod = m("OldMod", &[], "4.0.*");
        old_mod.id = "mod/old.mod".into();
        let fine = std::collections::BTreeMap::from([("mod/old.mod".to_owned(), "4.1".to_owned())]);

        let cleared = check_with_signals_and_fine(std::slice::from_ref(&old_mod), &[0], Some("v4.1.2"), &HashMap::new(), &fine);
        assert!(cleared.get(&0).is_none_or(|list| !list.iter().any(|i| i.outdated)));

        let expired = check_with_signals_and_fine(&[old_mod], &[0], Some("v4.2.0"), &HashMap::new(), &fine);
        assert!(expired[&0].iter().any(|i| i.outdated));
    }
}
