//! Disabled-mod risk scorecard: scores disabled mods against the active load
//! order using cached file and object sets, fuzzy dependencies, `replace_path`
//! clobbers, and Steam Workshop metadata signals.
//!
//! Adapted from Codex: Stellaris `validate/candidates.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::{BTreeSet, HashMap, HashSet};

use super::conflicts::{self, ModInput};
use super::patch;
use super::scan_cache::ScanCache;
use crate::mods::{Mod, archive, checks, collections, workshop_signals};

/// Risk classification for enabling a disabled mod against the active load order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RiskTier {
    Blocked,
    Conflict,
    Caution,
    Clean,
}

impl RiskTier {
    pub fn label(self) -> &'static str {
        match self {
            RiskTier::Blocked => "Blocked",
            RiskTier::Conflict => "Conflict",
            RiskTier::Caution => "Caution",
            RiskTier::Clean => "Clean",
        }
    }
}

/// Snapshot of active-mod file paths, directories, and object keys used for
/// scoring candidate disabled mods.
#[derive(Debug, Default)]
pub struct ActiveSnapshot {
    pub active_files: HashSet<String>,
    pub active_dir_counts: HashMap<String, usize>,
    pub gameplay_objects: HashSet<(String, String)>,
    pub asset_objects: HashSet<(String, String)>,
    pub enabled_indices: HashSet<usize>,
    pub descriptor_names: Vec<String>,
}

/// Scorecard result for one disabled mod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateScore {
    pub mod_index: usize,
    pub mod_id: String,
    pub name: String,
    pub tier: RiskTier,
    pub reasons: Vec<String>,
    pub gameplay_overlaps: usize,
    pub asset_overlaps: usize,
    pub object_overlaps: usize,
    pub missing_deps: Vec<String>,
    pub disabled_deps: Vec<String>,
    pub replace_path_clobbers: Vec<String>,
}

const GAMEPLAY_PREFIXES: &[&str] = &["common/", "events/", "interface/", "map/", "prescripted_countries/", "localisation/replace/"];

const ASSET_PREFIXES: &[&str] = &["gfx/", "sound/", "music/", "fonts/", "flags/"];

const IGNORED_PREFIXES: &[&str] = &["thumbnails/", ".idea/", ".cwtools/", ".git/"];

fn is_ignored_path(relpath: &str) -> bool {
    let lc = relpath.trim_start_matches('/').to_ascii_lowercase();
    if IGNORED_PREFIXES.iter().any(|p| lc.starts_with(p)) {
        return true;
    }
    let base = lc.rsplit('/').next().unwrap_or(&lc);
    base.starts_with("readme") || base.starts_with("license") || base.starts_with("changelog")
}

fn is_gameplay_path(relpath: &str) -> bool {
    let lc = relpath.trim_start_matches('/').to_ascii_lowercase();
    if ASSET_PREFIXES.iter().any(|p| lc.starts_with(p)) {
        return false;
    }
    GAMEPLAY_PREFIXES.iter().any(|p| lc.starts_with(p))
}

fn dir_of(relpath: &str) -> String {
    let norm = relpath.trim_start_matches('/');
    match norm.rsplit_once('/') {
        Some((dir, _)) => conflicts::vfs_path_key(dir),
        None => String::new(),
    }
}

fn mod_input(m: &Mod) -> ModInput {
    let mut root = m.content.clone();
    if let Some(path) = &root
        && let Ok(unpacked) = archive::files(path)
    {
        root = Some(unpacked);
    }
    ModInput {
        root,
        replace_path: m.descriptor.replace_path.clone(),
    }
}

fn build_active_snapshot(mods: &[Mod], enabled: &[usize], languages: &BTreeSet<String>, cache: &mut ScanCache) -> ActiveSnapshot {
    let active_mods: Vec<ModInput> = enabled
        .iter()
        .filter_map(|&i| mods.get(i))
        .filter(|m| !patch::is_patch(&m.id))
        .map(mod_input)
        .collect();
    let report = conflicts::analyze_cached(&active_mods, Some(languages), cache);

    let mut snap = ActiveSnapshot {
        enabled_indices: enabled.iter().copied().collect(),
        descriptor_names: mods.iter().map(|m| m.descriptor.name.clone()).collect(),
        ..ActiveSnapshot::default()
    };
    for (vfs_key, shippers) in &report.shippers {
        if shippers.is_empty() || is_ignored_path(vfs_key) {
            continue;
        }
        snap.active_files.insert(vfs_key.clone());
        let dir = dir_of(vfs_key);
        *snap.active_dir_counts.entry(dir).or_insert(0) += 1;
    }
    for (cat, key) in report.defined.keys() {
        if conflicts::repeats_across_files(cat) {
            continue;
        }
        let target = if is_gameplay_path(&format!("{cat}/x")) {
            &mut snap.gameplay_objects
        } else {
            &mut snap.asset_objects
        };
        target.insert((cat.clone(), key.clone()));
    }
    snap
}

/// Scores every disabled non-patch mod against `enabled` without mutating load
/// order or disk. Results are sorted highest risk first, then by name.
pub fn score_disabled(
    mods: &[Mod],
    enabled: &[usize],
    languages: &BTreeSet<String>,
    game_version: Option<&str>,
    signals: &HashMap<u64, workshop_signals::Signal>,
    cache: &mut ScanCache,
) -> Vec<CandidateScore> {
    let snap = build_active_snapshot(mods, enabled, languages, cache);
    let mut scores = Vec::new();

    for (idx, m) in mods.iter().enumerate() {
        if snap.enabled_indices.contains(&idx) || patch::is_patch(&m.id) {
            continue;
        }
        let name = crate::mods::display_name(m).to_owned();
        let files_exist = m.error.is_none() && m.content.as_ref().is_some_and(|p| p.exists());
        let steam_id = collections::steam_id_of(&m.id).or(m.descriptor.remote_file_id);
        let signal = steam_id.and_then(|id| signals.get(&id));

        let mut gameplay_overlaps = 0usize;
        let mut asset_overlaps = 0usize;
        let mut object_overlaps = 0usize;
        let mut replace_path_clobbers = Vec::new();

        if files_exist {
            let input = mod_input(m);
            let single = conflicts::analyze_cached(&[input], Some(languages), cache);
            for vfs_key in single.shippers.keys() {
                if is_ignored_path(vfs_key) {
                    continue;
                }
                if snap.active_files.contains(vfs_key) {
                    if is_gameplay_path(vfs_key) {
                        gameplay_overlaps += 1;
                    } else {
                        asset_overlaps += 1;
                    }
                }
            }
            for (cat, key) in single.defined.keys() {
                if conflicts::repeats_across_files(cat) {
                    continue;
                }
                let lookup = (cat.clone(), key.clone());
                if snap.gameplay_objects.contains(&lookup) {
                    object_overlaps += 1;
                } else if snap.asset_objects.contains(&lookup) {
                    asset_overlaps += 1;
                }
            }
            for rp in &m.descriptor.replace_path {
                let norm = conflicts::vfs_path_key(rp.trim_matches('/'));
                if norm.is_empty() {
                    continue;
                }
                let clobbered: usize = snap
                    .active_dir_counts
                    .iter()
                    .filter(|(dir, _)| *dir == &norm || conflicts::is_under(dir, &norm))
                    .map(|(_, &c)| c)
                    .sum();
                if clobbered > 0 {
                    replace_path_clobbers.push(format!("{rp} ({clobbered})"));
                }
            }
        }

        let mut missing_deps = Vec::new();
        let mut disabled_deps = Vec::new();
        for dep in &m.descriptor.dependencies {
            let matches = checks::match_dependency_indices(dep, &snap.descriptor_names);
            if matches.is_empty() {
                missing_deps.push(dep.clone());
            } else if !matches.iter().any(|&d| d != idx && snap.enabled_indices.contains(&d)) {
                disabled_deps.push(dep.clone());
            }
        }

        let supported = m.descriptor.game_version();
        let version_mismatch = game_version.is_some_and(|gv| !supported.is_empty() && !checks::version_matches(supported, gv));
        let confirmed = signal.and_then(|s| s.confirmed_for_game.as_deref());
        let delisted = signal.is_some_and(|s| s.delisted);
        let author_warning = signal.and_then(|s| s.author_warning.as_deref());

        let mut reasons = Vec::new();
        if !files_exist {
            reasons.push("Mod files are missing on disk".to_owned());
        }
        if delisted {
            reasons.push("Delisted on Steam Workshop".to_owned());
        }
        if !replace_path_clobbers.is_empty() {
            reasons.push(format!("replace_path clobbers active files: {}", replace_path_clobbers.join(", ")));
        }
        if object_overlaps > 0 {
            reasons.push(format!("{object_overlaps} gameplay object overlap(s)"));
        }
        if gameplay_overlaps > 0 {
            reasons.push(format!("{gameplay_overlaps} gameplay file overlap(s)"));
        }
        if asset_overlaps > 0 {
            reasons.push(format!("{asset_overlaps} asset/localisation overlap(s)"));
        }
        if !missing_deps.is_empty() {
            reasons.push(format!("Missing dependency: {}", missing_deps.join(", ")));
        }
        if !disabled_deps.is_empty() {
            reasons.push(format!("Disabled dependency: {}", disabled_deps.join(", ")));
        }
        if let Some(warn) = author_warning {
            reasons.push(format!("Author warning: {warn}"));
        }
        if version_mismatch {
            if let Some(tok) = confirmed {
                reasons.push(format!("Descriptor targets {supported} (Workshop mentions {tok})"));
            } else {
                reasons.push(format!("Descriptor targets older version {supported}"));
            }
        }

        let tier = if !files_exist || delisted {
            RiskTier::Blocked
        } else if gameplay_overlaps > 0 || object_overlaps > 0 || !replace_path_clobbers.is_empty() {
            RiskTier::Conflict
        } else if !missing_deps.is_empty()
            || !disabled_deps.is_empty()
            || author_warning.is_some()
            || (version_mismatch && confirmed.is_none())
            || asset_overlaps > 0
        {
            RiskTier::Caution
        } else {
            RiskTier::Clean
        };

        scores.push(CandidateScore {
            mod_index: idx,
            mod_id: m.id.clone(),
            name,
            tier,
            reasons,
            gameplay_overlaps,
            asset_overlaps,
            object_overlaps,
            missing_deps,
            disabled_deps,
            replace_path_clobbers,
        });
    }

    scores.sort_by(|a, b| a.tier.cmp(&b.tier).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    scores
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
                "drukhal-cand-{name}-{}-{}",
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

    fn make_mod(id: &str, name: &str, root: Option<PathBuf>, version: &str, deps: &[&str], replace_path: &[&str]) -> Mod {
        Mod {
            id: id.to_owned(),
            descriptor: Descriptor {
                name: name.to_owned(),
                supported_version: version.to_owned(),
                dependencies: deps.iter().map(|s| (*s).to_owned()).collect(),
                replace_path: replace_path.iter().map(|s| (*s).to_owned()).collect(),
                ..Descriptor::default()
            },
            content: root,
            source: Source::Local,
            load_position: None,
            error: None,
            steam: None,
            requires: Vec::new(),
        }
    }

    #[test]
    fn classifies_all_four_risk_tiers() {
        let tmp = TempDir::new("tiers");
        let active = tmp.path().join("active");
        let conflict = tmp.path().join("conflict");
        let caution = tmp.path().join("caution");
        let clean = tmp.path().join("clean");

        write(&active, "common/buildings/00_a.txt", "b_shared = { cost = 1 }\n");
        write(&conflict, "common/buildings/01_c.txt", "b_shared = { cost = 2 }\n");
        write(&caution, "common/traits/00_t.txt", "t_ok = {}\n");
        write(&clean, "common/edicts/00_e.txt", "e_clean = {}\n");

        let mods = vec![
            make_mod("mod/active.mod", "Active", Some(active), "4.6.*", &[], &[]),
            make_mod("mod/missing.mod", "MissingFiles", None, "4.6.*", &[], &[]),
            make_mod("mod/conflict.mod", "Overlap", Some(conflict), "4.6.*", &[], &[]),
            make_mod("mod/caution.mod", "OldDep", Some(caution), "4.5.*", &["Ghost Dep"], &[]),
            make_mod("mod/clean.mod", "CleanMod", Some(clean), "4.6.*", &[], &[]),
        ];

        let mut cache = ScanCache::default();
        let results = score_disabled(&mods, &[0], &BTreeSet::new(), Some("v4.6.2"), &HashMap::new(), &mut cache);
        let tier_of = |name: &str| results.iter().find(|r| r.name == name).unwrap().tier;
        assert_eq!(tier_of("MissingFiles"), RiskTier::Blocked);
        assert_eq!(tier_of("Overlap"), RiskTier::Conflict);
        assert_eq!(tier_of("OldDep"), RiskTier::Caution);
        assert_eq!(tier_of("CleanMod"), RiskTier::Clean);
    }
}
