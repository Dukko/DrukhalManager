//! Read-only What-If load-order simulator and Flip-Order preview for Tier-1
//! file conflicts. Never mutates `State` or files on disk.
//!
//! Adapted from Codex: Stellaris `validate/whatif.py` and
//! `api/routers/conflicts.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::conflicts::{self, ModInput, Report};
use super::patch;
use super::scan_cache::ScanCache;
use crate::mods::{Mod, archive, checks};

const MAX_DELTA_ITEMS: usize = 200;

/// Where a simulated Enable operation places a disabled mod.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    Bottom,
    Top,
    Index(usize),
}

/// One staged change inside a [`WhatIfRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhatIfOp {
    Enable { mod_index: usize, placement: Placement },
    Disable { mod_index: usize },
    Move { mod_index: usize, to: usize },
}

/// A batch of simulated load-order changes evaluated strictly in memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhatIfRequest {
    pub ops: Vec<WhatIfOp>,
}

/// A conflict whose winning mod changes under the simulated load order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinnerChange {
    pub kind: String,
    pub target: String,
    pub before_winner: String,
    pub after_winner: String,
}

/// Delta summary produced by [`simulate`] or [`preview_flip_order`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatIfReport {
    pub proposed_order: Vec<usize>,
    pub file_conflicts_delta: isize,
    pub object_conflicts_delta: isize,
    pub new_file_conflicts: Vec<String>,
    pub resolved_file_conflicts: Vec<String>,
    pub new_object_conflicts: Vec<(String, String)>,
    pub resolved_object_conflicts: Vec<(String, String)>,
    pub winner_changes: Vec<WinnerChange>,
    pub new_dep_issues: Vec<String>,
    pub resolved_dep_issues: Vec<String>,
    pub replace_path_warnings: Vec<String>,
}

fn pin_patches_last(order: &mut Vec<usize>, mods: &[Mod]) {
    let mut normal = Vec::with_capacity(order.len());
    let mut patches = Vec::new();
    for idx in order.drain(..) {
        if mods.get(idx).is_some_and(|m| patch::is_patch(&m.id)) {
            patches.push(idx);
        } else {
            normal.push(idx);
        }
    }
    normal.extend(patches);
    *order = normal;
}

fn apply_ops(mods: &[Mod], current_enabled: &[usize], ops: &[WhatIfOp]) -> Vec<usize> {
    let mut order = current_enabled.to_vec();
    for op in ops {
        match *op {
            WhatIfOp::Disable { mod_index } => {
                order.retain(|&i| i != mod_index);
            }
            WhatIfOp::Move { mod_index, to } => {
                if let Some(pos) = order.iter().position(|&i| i == mod_index) {
                    order.remove(pos);
                    let insert_at = to.min(order.len());
                    order.insert(insert_at, mod_index);
                }
            }
            WhatIfOp::Enable { mod_index, placement } => {
                if mod_index >= mods.len() {
                    continue;
                }
                order.retain(|&i| i != mod_index);
                match placement {
                    Placement::Top => order.insert(0, mod_index),
                    Placement::Bottom => order.push(mod_index),
                    Placement::Index(at) => order.insert(at.min(order.len()), mod_index),
                }
            }
        }
    }
    pin_patches_last(&mut order, mods);
    order
}

fn scan_order(mods: &[Mod], order: &[usize], languages: &BTreeSet<String>, cache: &mut ScanCache) -> (Vec<String>, Report) {
    let scanned: Vec<&Mod> = order.iter().filter_map(|&i| mods.get(i)).filter(|m| !patch::is_patch(&m.id)).collect();
    let names: Vec<String> = scanned.iter().map(|m| crate::mods::display_name(m).to_owned()).collect();
    let inputs: Vec<ModInput> = scanned
        .iter()
        .map(|m| {
            let mut root = m.content.clone();
            if let Some(p) = &root
                && let Ok(unpacked) = archive::files(p)
            {
                root = Some(unpacked);
            }
            ModInput {
                root,
                replace_path: m.descriptor.replace_path.clone(),
            }
        })
        .collect();
    let report = conflicts::analyze_cached(&inputs, Some(languages), cache);
    (names, report)
}

fn file_winners(names: &[String], report: &Report) -> BTreeMap<String, String> {
    report
        .files
        .iter()
        .filter_map(|fc| {
            let win = *fc.mods.last()?;
            Some((fc.path.clone(), names.get(win)?.clone()))
        })
        .collect()
}

fn object_winners(names: &[String], report: &Report) -> BTreeMap<(String, String), String> {
    report
        .objects
        .iter()
        .filter_map(|oc| {
            let (win_idx, _) = oc.winner()?;
            let win_mod = oc.definitions[win_idx].mod_position;
            Some(((oc.category.clone(), oc.key.clone()), names.get(win_mod)?.clone()))
        })
        .collect()
}

fn dep_issue_set(mods: &[Mod], order: &[usize], game_version: Option<&str>) -> BTreeSet<String> {
    let issues = checks::check(mods, order, game_version);
    let mut out = BTreeSet::new();
    for (idx, list) in issues {
        let name = mods.get(idx).map(crate::mods::display_name).unwrap_or("");
        for issue in list {
            if issue.severity == checks::Severity::Warning {
                out.insert(format!("{name}: {}", issue.message));
            }
        }
    }
    out
}

/// Evaluates `req` against `current_enabled` strictly in memory and returns
/// conflict, winner-change, dependency, and `replace_path` deltas.
pub fn simulate(
    mods: &[Mod],
    current_enabled: &[usize],
    req: &WhatIfRequest,
    languages: &BTreeSet<String>,
    game_version: Option<&str>,
    cache: &mut ScanCache,
) -> WhatIfReport {
    let proposed_order = apply_ops(mods, current_enabled, &req.ops);
    let (base_names, base_report) = scan_order(mods, current_enabled, languages, cache);
    let (sim_names, sim_report) = scan_order(mods, &proposed_order, languages, cache);

    let base_files = file_winners(&base_names, &base_report);
    let sim_files = file_winners(&sim_names, &sim_report);
    let base_objs = object_winners(&base_names, &base_report);
    let sim_objs = object_winners(&sim_names, &sim_report);

    let mut winner_changes = Vec::new();
    for (path, after) in &sim_files {
        if let Some(before) = base_files.get(path)
            && before != after
        {
            winner_changes.push(WinnerChange {
                kind: "file".to_owned(),
                target: path.clone(),
                before_winner: before.clone(),
                after_winner: after.clone(),
            });
        }
    }
    for ((cat, key), after) in &sim_objs {
        if let Some(before) = base_objs.get(&(cat.clone(), key.clone()))
            && before != after
        {
            winner_changes.push(WinnerChange {
                kind: cat.clone(),
                target: key.clone(),
                before_winner: before.clone(),
                after_winner: after.clone(),
            });
        }
    }
    winner_changes.truncate(MAX_DELTA_ITEMS);

    let new_file_conflicts: Vec<String> = sim_files
        .keys()
        .filter(|p| !base_files.contains_key(*p))
        .take(MAX_DELTA_ITEMS)
        .cloned()
        .collect();
    let resolved_file_conflicts: Vec<String> = base_files
        .keys()
        .filter(|p| !sim_files.contains_key(*p))
        .take(MAX_DELTA_ITEMS)
        .cloned()
        .collect();
    let new_object_conflicts: Vec<(String, String)> = sim_objs.keys().filter(|k| !base_objs.contains_key(*k)).take(MAX_DELTA_ITEMS).cloned().collect();
    let resolved_object_conflicts: Vec<(String, String)> = base_objs.keys().filter(|k| !sim_objs.contains_key(*k)).take(MAX_DELTA_ITEMS).cloned().collect();

    let base_deps = dep_issue_set(mods, current_enabled, game_version);
    let sim_deps = dep_issue_set(mods, &proposed_order, game_version);
    let new_dep_issues: Vec<String> = sim_deps.difference(&base_deps).cloned().collect();
    let resolved_dep_issues: Vec<String> = base_deps.difference(&sim_deps).cloned().collect();

    let mut replace_path_warnings = Vec::new();
    let base_set: HashMap<&str, usize> = base_report.shippers.iter().map(|(k, v)| (k.as_str(), v.len())).collect();
    for (pos, &mod_idx) in proposed_order.iter().enumerate() {
        let Some(m) = mods.get(mod_idx) else { continue };
        for rp in &m.descriptor.replace_path {
            let norm = rp.trim_matches('/');
            let before_count = base_report.replace_path_mods(norm).len();
            let newly_covered = pos > 0 && base_set.keys().any(|p| conflicts::is_under(p, norm));
            if newly_covered && !current_enabled.contains(&mod_idx) {
                replace_path_warnings.push(format!("{} declares replace_path=\"{rp}\"", crate::mods::display_name(m)));
            } else if before_count > 0 && current_enabled.iter().position(|&i| i == mod_idx).is_some_and(|old| pos > old) {
                replace_path_warnings.push(format!("Moving {} later shifts replace_path=\"{rp}\"", crate::mods::display_name(m)));
            }
        }
    }

    WhatIfReport {
        proposed_order,
        file_conflicts_delta: sim_report.files.len() as isize - base_report.files.len() as isize,
        object_conflicts_delta: sim_report.objects.len() as isize - base_report.objects.len() as isize,
        new_file_conflicts,
        resolved_file_conflicts,
        new_object_conflicts,
        resolved_object_conflicts,
        winner_changes,
        new_dep_issues,
        resolved_dep_issues,
        replace_path_warnings,
    }
}

/// Previews moving `mover_id` directly after `anchor_id` (so `mover_id` wins a
/// Tier-1 file conflict against `anchor_id`) and returns the full side-effect delta.
pub fn preview_flip_order(
    mods: &[Mod],
    current_enabled: &[usize],
    mover_id: &str,
    anchor_id: &str,
    languages: &BTreeSet<String>,
    game_version: Option<&str>,
    cache: &mut ScanCache,
) -> Option<WhatIfReport> {
    let mover_pos = current_enabled.iter().position(|&i| mods.get(i).is_some_and(|m| m.id == mover_id))?;
    let anchor_pos = current_enabled.iter().position(|&i| mods.get(i).is_some_and(|m| m.id == anchor_id))?;
    if mover_pos >= anchor_pos {
        return None;
    }
    let mover_index = current_enabled[mover_pos];
    // After removing `mover_pos`, `anchor_pos` shifts left by 1, so inserting at
    // `anchor_pos` places `mover_index` directly after `anchor_id`.
    let req = WhatIfRequest {
        ops: vec![WhatIfOp::Move {
            mod_index: mover_index,
            to: anchor_pos,
        }],
    };
    Some(simulate(mods, current_enabled, &req, languages, game_version, cache))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::{Descriptor, Source};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "drukhal-whatif-{name}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn make_mod(id: &str, name: &str, root: PathBuf, deps: &[&str]) -> Mod {
        Mod {
            id: id.to_owned(),
            descriptor: Descriptor {
                name: name.to_owned(),
                dependencies: deps.iter().map(|s| (*s).to_owned()).collect(),
                ..Descriptor::default()
            },
            content: Some(root),
            source: Source::Local,
            load_position: None,
            error: None,
            steam: None,
            requires: Vec::new(),
        }
    }

    #[test]
    fn simulates_enable_disable_and_flip_order_with_side_effects() {
        let tmp = TempDir::new("flip");
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        let c = tmp.path().join("c");

        write(&a, "common/buildings/00_same.txt", "b1 = { cost = 1 }\nb_only_a = { cost = 1 }\n");
        write(&b, "common/buildings/00_same.txt", "b1 = { cost = 2 }\n");
        write(&c, "common/buildings/00_same.txt", "b1 = { cost = 3 }\n");

        let mods = vec![
            make_mod("mod/a.mod", "Alpha", a, &[]),
            make_mod("mod/b.mod", "Beta", b, &["Alpha"]),
            make_mod("mod/c.mod", "Gamma", c, &[]),
        ];
        let mut cache = ScanCache::default();
        let langs = BTreeSet::new();

        let sim = simulate(
            &mods,
            &[0, 1],
            &WhatIfRequest {
                ops: vec![WhatIfOp::Enable {
                    mod_index: 2,
                    placement: Placement::Bottom,
                }],
            },
            &langs,
            None,
            &mut cache,
        );
        assert_eq!(sim.proposed_order, vec![0, 1, 2]);
        assert!(
            sim.winner_changes
                .iter()
                .any(|w| w.target == "common/buildings/00_same.txt" && w.after_winner == "Gamma")
        );

        // Flipping Alpha after Beta makes Alpha win the file conflict, while flagging the broken dep.
        let flip = preview_flip_order(&mods, &[0, 1], "mod/a.mod", "mod/b.mod", &langs, None, &mut cache).unwrap();
        assert_eq!(flip.proposed_order, vec![1, 0]);
        assert!(flip.winner_changes.iter().any(|w| w.before_winner == "Beta" && w.after_winner == "Alpha"));
        assert!(!flip.new_dep_issues.is_empty(), "{:?}", flip.new_dep_issues);
    }
}
