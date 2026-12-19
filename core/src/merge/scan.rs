//! A conflict scan of the load order, start to finish, without a UI: what
//! the Conflicts view shows comes from [`run`], and which conflicts the
//! player set aside from [`Ignores`].
//!
//! The steps are those the GTK app ran: the merged patch is left out (its
//! objects are resolutions, not conflicts), zipped mods are read from an
//! unpacked copy, files and verdicts come from the scan cache when they
//! haven't changed, and the conflicts that need no AI are worked out.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::conflicts::{self, Definition, FileConflict, ModInput, ObjectConflict, Report};
use super::ignore_rules::Rules;
use super::patch::{self, Print};
use super::scan_cache::{ScanCache, file_sha256};
use super::source;
use crate::mods::{self, Mod, archive};

/// What a scan found, and what it was a scan of.
pub struct Analysis {
    /// The load order's revision when scanned, to tell when it's stale.
    pub revision: u64,
    /// The scanned mods' names, ids and folders (unpacked for zips), by
    /// scanned position: the load order without the merged patch.
    pub names: Vec<String>,
    pub ids: Vec<String>,
    pub roots: Vec<Option<PathBuf>>,
    pub report: Report,
    /// Object conflicts that need no AI, by index into `report.objects`,
    /// with why.
    pub simple: HashMap<usize, String>,
    /// For each scanned mod, the mods it depends on.
    pub depends_on: Vec<BTreeSet<usize>>,
    /// Single-mod FIOS objects silently beaten by vanilla's earlier filename.
    pub vanilla_fios: Vec<super::vanilla_fios::VanillaWinsFios>,
    pub seconds: f32,
}

impl std::fmt::Debug for Analysis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Analysis")
            .field("objects", &self.report.objects.len())
            .field("files", &self.report.files.len())
            .finish()
    }
}

impl Analysis {
    pub fn name(&self, position: usize) -> &str {
        &self.names[position]
    }
}

/// Scans the enabled mods of `mods` (indices in load order). Blocking, and
/// slow on a big load order: run it off the UI thread.
pub fn run(
    mods: &[Mod],
    enabled: &[usize],
    revision: u64,
    languages: &BTreeSet<String>,
    game_dir: Option<&std::path::Path>,
    game_version: Option<&str>,
) -> Analysis {
    run_inner(mods, enabled, revision, languages, game_dir, game_version, None).0
}

/// Like [`run`], also computing current fingerprints for the individually
/// ignored conflicts in `ignored` using the scan cache before saving it.
pub fn run_for_ignores(
    mods: &[Mod],
    enabled: &[usize],
    revision: u64,
    languages: &BTreeSet<String>,
    game_dir: Option<&std::path::Path>,
    game_version: Option<&str>,
    ignored: &BTreeSet<String>,
) -> (Analysis, BTreeMap<String, Vec<Print>>) {
    run_inner(mods, enabled, revision, languages, game_dir, game_version, Some(ignored))
}

fn run_inner(
    mods: &[Mod],
    enabled: &[usize],
    revision: u64,
    languages: &BTreeSet<String>,
    game_dir: Option<&std::path::Path>,
    game_version: Option<&str>,
    ignored: Option<&BTreeSet<String>>,
) -> (Analysis, BTreeMap<String, Vec<Print>>) {
    let started = std::time::Instant::now();
    let scanned: Vec<&Mod> = enabled.iter().filter_map(|&i| mods.get(i)).filter(|m| !patch::is_patch(&m.id)).collect();
    let names: Vec<String> = scanned.iter().map(|m| mods::display_name(m).to_owned()).collect();
    let ids: Vec<String> = scanned.iter().map(|m| m.id.clone()).collect();
    let descriptor_names: Vec<String> = scanned.iter().map(|m| m.descriptor.name.clone()).collect();
    let dependencies: Vec<Vec<String>> = scanned.iter().map(|m| m.descriptor.dependencies.clone()).collect();
    let depends_on = conflicts::depends_on(&descriptor_names, &dependencies);
    let mut inputs: Vec<ModInput> = scanned
        .iter()
        .map(|m| ModInput {
            root: m.content.clone(),
            replace_path: m.descriptor.replace_path.clone(),
        })
        .collect();
    // Zipped mods are read from an unpacked copy; one that can't be
    // unpacked stays a zip, which the scan reports.
    for input in &mut inputs {
        if let Some(root) = &input.root
            && let Ok(files) = archive::files(root)
        {
            input.root = Some(files);
        }
    }
    let roots: Vec<Option<PathBuf>> = inputs.iter().map(|i| i.root.clone().filter(|r| r.is_dir())).collect();
    crate::diagnostics::log!("scan", "Scanning {} mods for conflicts", inputs.len());
    let cache_path = ScanCache::path();
    let mut cache = ScanCache::load(&cache_path);
    let report = conflicts::analyze_cached(&inputs, Some(languages), &mut cache);
    let simple = super::trivial::simple_conflicts_cached(&report, &roots, &names, game_dir, game_version, &mut cache);
    let vanilla_fios = game_dir.map(|dir| super::vanilla_fios::find(&report, &ids, &names, dir)).unwrap_or_default();
    let seconds = started.elapsed().as_secs_f32();
    crate::diagnostics::log!(
        "scan",
        "Scan done in {seconds:.1}s: {} file and {} object conflicts, {} files with errors, {} mods skipped",
        report.files.len(),
        report.objects.len(),
        report.errors.len(),
        report.skipped.len()
    );
    let analysis = Analysis {
        revision,
        names,
        ids,
        roots,
        report,
        simple,
        depends_on,
        vanilla_fios,
        seconds,
    };
    let ignored_prints = match ignored {
        Some(keys) => collect_ignored_prints_cached(&analysis, keys, &mut cache),
        None => BTreeMap::new(),
    };
    if let Err(e) = cache.save(&cache_path) {
        crate::diagnostics::log!("scan", "Could not save the conflict scan cache: {e}");
    }
    (analysis, ignored_prints)
}

// Keys for ignored conflicts, stored in the settings' `ignored` set. Kept
// as the GTK app wrote them, so existing settings still apply.
pub fn file_key(path: &str) -> String {
    format!("file:{}", conflicts::vfs_path_key(path))
}
pub fn object_key(category: &str, key: &str) -> String {
    format!("object:{category}:{key}")
}
pub fn files_folder_key(folder: &str) -> String {
    format!("files-in:{}", conflicts::vfs_path_key(folder))
}
pub fn objects_folder_key(category: &str) -> String {
    format!("objects-in:{category}")
}

/// Whether `key` ignores a single file or object conflict whose sources can
/// be fingerprinted across updates.
pub fn is_tracked_ignore_key(key: &str) -> bool {
    key.starts_with("file:") || key.starts_with("object:")
}

pub fn file_folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn file_conflict_prints_with(analysis: &Analysis, conflict: &FileConflict, hash_file: &mut impl FnMut(&Path) -> Option<String>) -> Vec<Print> {
    let shippers = analysis.report.shippers_for(&conflict.path);
    let mut prints = Vec::with_capacity(conflict.mods.len());
    for &pos in &conflict.mods {
        let (Some(id), Some(name), Some(Some(root))) = (analysis.ids.get(pos), analysis.names.get(pos), analysis.roots.get(pos)) else {
            return Vec::new();
        };
        let rel_path = shippers
            .and_then(|list| list.iter().find(|(p, _)| *p == pos).map(|(_, path)| path.as_str()))
            .unwrap_or(conflict.path.as_str());
        let Some(full) = source::contained(root, rel_path) else {
            return Vec::new();
        };
        let Some(hash) = hash_file(&full) else {
            return Vec::new();
        };
        prints.push(Print {
            mod_id: id.clone(),
            name: name.clone(),
            file: rel_path.to_owned(),
            hash,
        });
    }
    if prints.len() != conflict.mods.len() {
        return Vec::new();
    }
    prints
}

/// Fingerprints of every mod's copy of `conflict`, in load order. Empty if any
/// mod's copy cannot be read.
pub fn file_conflict_prints(analysis: &Analysis, conflict: &FileConflict) -> Vec<Print> {
    file_conflict_prints_with(analysis, conflict, &mut file_sha256)
}

fn object_conflict_prints_with(
    analysis: &Analysis,
    conflict: &ObjectConflict,
    sources: &source::Files,
    hash_file: &mut impl FnMut(&Path) -> Option<String>,
) -> Vec<Print> {
    let mut prints = Vec::with_capacity(conflict.definitions.len());
    for def in &conflict.definitions {
        let (Some(id), Some(name), Some(Some(root))) = (
            analysis.ids.get(def.mod_position),
            analysis.names.get(def.mod_position),
            analysis.roots.get(def.mod_position),
        ) else {
            return Vec::new();
        };
        let hash = match sources.object(root, &def.file, &conflict.category, &conflict.key) {
            Some(text) => patch::fingerprint(&text),
            None => {
                let Some(full) = source::contained(root, &def.file) else {
                    return Vec::new();
                };
                let Some(sha) = hash_file(&full) else {
                    return Vec::new();
                };
                format!("file:{sha}")
            }
        };
        prints.push(Print {
            mod_id: id.clone(),
            name: name.clone(),
            file: def.file.clone(),
            hash,
        });
    }
    if prints.len() != conflict.definitions.len() {
        return Vec::new();
    }
    prints
}

/// Fingerprints of every definition in `conflict`. Empty if any definition or
/// its backing file cannot be read.
pub fn object_conflict_prints(analysis: &Analysis, conflict: &ObjectConflict) -> Vec<Print> {
    object_conflict_prints_with(analysis, conflict, &source::Files::default(), &mut file_sha256)
}

fn collect_ignored_prints_with(
    analysis: &Analysis,
    ignored: &BTreeSet<String>,
    hash_file: &mut impl FnMut(&Path) -> Option<String>,
) -> BTreeMap<String, Vec<Print>> {
    if !ignored.iter().any(|k| is_tracked_ignore_key(k)) {
        return BTreeMap::new();
    }
    let mut out = BTreeMap::new();
    for conflict in &analysis.report.files {
        let key = file_key(&conflict.path);
        if ignored.contains(&key) {
            let prints = file_conflict_prints_with(analysis, conflict, hash_file);
            if !prints.is_empty() {
                out.insert(key, prints);
            }
        }
    }
    let sources = source::Files::default();
    for conflict in &analysis.report.objects {
        let key = object_key(&conflict.category, &conflict.key);
        if ignored.contains(&key) {
            let prints = object_conflict_prints_with(analysis, conflict, &sources, hash_file);
            if !prints.is_empty() {
                out.insert(key, prints);
            }
        }
    }
    out
}

/// Current fingerprints for every tracked key in `ignored` present in `analysis`,
/// reusing `cache` for raw file hashes.
pub fn collect_ignored_prints_cached(analysis: &Analysis, ignored: &BTreeSet<String>, cache: &mut ScanCache) -> BTreeMap<String, Vec<Print>> {
    collect_ignored_prints_with(analysis, ignored, &mut |p| cache.file_hash(p))
}

/// Current fingerprints for every tracked key in `ignored` present in `analysis`.
pub fn collect_ignored_prints(analysis: &Analysis, ignored: &BTreeSet<String>) -> BTreeMap<String, Vec<Print>> {
    collect_ignored_prints_with(analysis, ignored, &mut file_sha256)
}

/// Populates missing baselines for legacy ignored keys without flagging them as
/// changed on first scan after upgrade. Returns `true` if `baseline` changed.
pub fn seed_missing_ignored_prints(ignored: &BTreeSet<String>, baseline: &mut BTreeMap<String, Vec<Print>>, current: &BTreeMap<String, Vec<Print>>) -> bool {
    let mut changed = false;
    for key in ignored {
        if !is_tracked_ignore_key(key) {
            continue;
        }
        if baseline.get(key).is_none_or(Vec::is_empty)
            && let Some(prints) = current.get(key)
            && !prints.is_empty()
        {
            baseline.insert(key.clone(), prints.clone());
            changed = true;
        }
    }
    changed
}

/// Compares stored `baseline` fingerprints against `current` for every tracked
/// key in `ignored` present in `analysis`. Returns human-readable change
/// reasons per changed key.
pub fn diff_ignored(
    analysis: &Analysis,
    ignored: &BTreeSet<String>,
    baseline: &BTreeMap<String, Vec<Print>>,
    current: &BTreeMap<String, Vec<Print>>,
) -> BTreeMap<String, Vec<String>> {
    let enabled_ids: HashSet<&str> = analysis.ids.iter().map(String::as_str).collect();
    let pos_by_id: HashMap<&str, usize> = analysis.ids.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    let mut changed = BTreeMap::new();

    for conflict in &analysis.report.files {
        let key = file_key(&conflict.path);
        if !ignored.contains(&key) {
            continue;
        }
        let (Some(base), Some(curr)) = (baseline.get(&key).filter(|v| !v.is_empty()), current.get(&key).filter(|v| !v.is_empty())) else {
            continue;
        };
        let reasons = diff_conflict_prints(None, base, curr, &enabled_ids, &pos_by_id);
        if !reasons.is_empty() {
            changed.insert(key, reasons);
        }
    }

    for conflict in &analysis.report.objects {
        let key = object_key(&conflict.category, &conflict.key);
        if !ignored.contains(&key) {
            continue;
        }
        let (Some(base), Some(curr)) = (baseline.get(&key).filter(|v| !v.is_empty()), current.get(&key).filter(|v| !v.is_empty())) else {
            continue;
        };
        let reasons = diff_conflict_prints(Some(&conflict.category), base, curr, &enabled_ids, &pos_by_id);
        if !reasons.is_empty() {
            changed.insert(key, reasons);
        }
    }

    changed
}

fn diff_conflict_prints(category: Option<&str>, base: &[Print], curr: &[Print], enabled_ids: &HashSet<&str>, pos_by_id: &HashMap<&str, usize>) -> Vec<String> {
    let mut base_by_mod: HashMap<&str, Vec<&Print>> = HashMap::new();
    for p in base {
        base_by_mod.entry(p.mod_id.as_str()).or_default().push(p);
    }
    let mut curr_by_mod: HashMap<&str, Vec<&Print>> = HashMap::new();
    let mut curr_order: Vec<&str> = Vec::new();
    for p in curr {
        if !curr_by_mod.contains_key(p.mod_id.as_str()) {
            curr_order.push(p.mod_id.as_str());
        }
        curr_by_mod.entry(p.mod_id.as_str()).or_default().push(p);
    }

    let mut reasons = Vec::new();
    let mut seen_reasons = HashSet::new();

    for &mod_id in &curr_order {
        let curr_prints = &curr_by_mod[mod_id];
        let name = curr_prints[0].name.as_str();
        match base_by_mod.get(mod_id) {
            None => {
                let msg = if category.is_some() {
                    tf!("{name} also defines it", name = name)
                } else {
                    tf!("{name} now ships this file", name = name)
                };
                push_unique(&mut reasons, &mut seen_reasons, msg);
            }
            Some(base_prints) => {
                let mut base_hashes: Vec<&str> = base_prints.iter().map(|p| p.hash.as_str()).collect();
                let mut curr_hashes: Vec<&str> = curr_prints.iter().map(|p| p.hash.as_str()).collect();
                base_hashes.sort_unstable();
                curr_hashes.sort_unstable();
                if base_hashes != curr_hashes {
                    push_unique(&mut reasons, &mut seen_reasons, tf!("{name} changed it", name = name));
                }
            }
        }
    }

    for p in base {
        if enabled_ids.contains(p.mod_id.as_str()) && !curr_by_mod.contains_key(p.mod_id.as_str()) {
            let msg = if category.is_some() {
                tf!("{name} no longer defines it", name = &p.name)
            } else {
                tf!("{name} no longer ships this file", name = &p.name)
            };
            push_unique(&mut reasons, &mut seen_reasons, msg);
        }
    }

    if let Some(category) = category
        && reasons.is_empty()
    {
        let files_moved = curr_order.iter().any(|mod_id| {
            let Some(base_prints) = base_by_mod.get(mod_id) else {
                return false;
            };
            sorted_files(base_prints) != sorted_files(&curr_by_mod[mod_id])
        });
        if files_moved {
            let base_restricted: Vec<&Print> = base.iter().filter(|p| curr_by_mod.contains_key(p.mod_id.as_str())).collect();
            let curr_all: Vec<&Print> = curr.iter().collect();
            if let (Some((base_c, base_kept)), Some((curr_c, curr_kept))) = (
                make_object_conflict(category, &base_restricted, pos_by_id),
                make_object_conflict(category, &curr_all, pos_by_id),
            ) && let (Some((bw, _)), Some((cw, _))) = (base_c.winner(), curr_c.winner())
                && base_kept[bw].mod_id != curr_kept[cw].mod_id
            {
                let mut any_reported = false;
                for &mod_id in &curr_order {
                    let Some(base_prints) = base_by_mod.get(mod_id) else {
                        continue;
                    };
                    let curr_prints = &curr_by_mod[mod_id];
                    if sorted_files(base_prints) != sorted_files(curr_prints) {
                        let moved = curr_prints
                            .iter()
                            .find(|cp| !base_prints.iter().any(|bp| bp.file == cp.file))
                            .unwrap_or(&curr_prints[0]);
                        push_unique(
                            &mut reasons,
                            &mut seen_reasons,
                            tf!("{name} moved it to {file}", name = &moved.name, file = &moved.file),
                        );
                        any_reported = true;
                    }
                }
                if !any_reported {
                    push_unique(&mut reasons, &mut seen_reasons, tf!("{name} now wins", name = &curr_kept[cw].name));
                }
            }
        }
    }

    reasons
}

fn push_unique(reasons: &mut Vec<String>, seen: &mut HashSet<String>, reason: String) {
    if seen.insert(reason.clone()) {
        reasons.push(reason);
    }
}

fn make_object_conflict<'a>(category: &str, prints: &[&'a Print], pos_by_id: &HashMap<&str, usize>) -> Option<(ObjectConflict, Vec<&'a Print>)> {
    let mut pairs: Vec<(Definition, &'a Print)> = prints
        .iter()
        .filter_map(|&p| {
            let &pos = pos_by_id.get(p.mod_id.as_str())?;
            Some((
                Definition {
                    mod_position: pos,
                    file: p.file.clone(),
                },
                p,
            ))
        })
        .collect();
    if pairs.is_empty() {
        return None;
    }
    pairs.sort_by(|a, b| (a.0.mod_position, &a.0.file).cmp(&(b.0.mod_position, &b.0.file)));
    let (defs, kept): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
    Some((
        ObjectConflict {
            category: category.to_owned(),
            key: String::new(),
            definitions: defs,
        },
        kept,
    ))
}

fn sorted_files(prints: &[&Print]) -> Vec<String> {
    let mut files: Vec<String> = prints.iter().map(|p| p.file.clone()).collect();
    files.sort();
    files
}

/// What hides conflicts: keys ignored one at a time or by folder, and
/// the ignore rules, which need the mod names by scanned position.
pub struct Ignores<'a> {
    pub keys: &'a BTreeSet<String>,
    /// Tracked single-item keys whose sources changed since they were ignored,
    /// so they resurface instead of staying hidden by `keys`.
    pub changed: &'a BTreeSet<String>,
    pub rules: &'a Rules,
    pub names: &'a [String],
    /// Each mod's dependencies, when conflicts with them are hidden.
    pub dependencies: Option<&'a [BTreeSet<usize>]>,
}

impl Ignores<'_> {
    /// Whether a file override is ignored, directly, through its folder,
    /// or by a rule.
    pub fn file(&self, c: &FileConflict) -> bool {
        let key = file_key(&c.path);
        (self.keys.contains(&key) && !self.changed.contains(&key))
            || self.keys.contains(&files_folder_key(file_folder(&c.path)))
            || self.rules.hiding_file(c, self.names).is_some()
            || self.dependencies.is_some_and(|d| c.builds_on_dependencies(d))
    }

    pub fn object(&self, c: &ObjectConflict) -> bool {
        let key = object_key(&c.category, &c.key);
        (self.keys.contains(&key) && !self.changed.contains(&key))
            || self.keys.contains(&objects_folder_key(&c.category))
            || self.rules.hiding_object(c, self.names).is_some()
            || self.dependencies.is_some_and(|d| c.builds_on_dependencies(d))
    }
}

/// A rule line hiding every conflict between exactly these mods, for the
/// settings' ignore rules: `** | Mod A | Mod B`.
pub fn mods_rule(names: &[&str]) -> String {
    let mut names: Vec<&str> = names.to_vec();
    names.sort_unstable();
    names.dedup();
    format!("** | {}", names.join(" | "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::conflicts::Definition;

    #[test]
    fn keys_and_rules_hide_conflicts() {
        let object = ObjectConflict {
            category: "common/buildings".into(),
            key: "lab".into(),
            definitions: vec![
                Definition {
                    mod_position: 0,
                    file: "common/buildings/a.txt".into(),
                },
                Definition {
                    mod_position: 1,
                    file: "common/buildings/b.txt".into(),
                },
            ],
        };
        let names = vec!["Mod A".to_owned(), "Mod B".to_owned()];
        let rules = Rules::parse("");
        let mut keys = BTreeSet::new();
        let empty = BTreeSet::new();
        assert!(
            !Ignores {
                keys: &keys,
                changed: &empty,
                rules: &rules,
                names: &names,
                dependencies: None
            }
            .object(&object)
        );
        keys.insert(objects_folder_key("common/buildings"));
        assert!(
            Ignores {
                keys: &keys,
                changed: &empty,
                rules: &rules,
                names: &names,
                dependencies: None
            }
            .object(&object)
        );
        let rules = Rules::parse(&mods_rule(&["Mod B", "Mod A"]));
        assert!(
            Ignores {
                keys: &BTreeSet::new(),
                changed: &empty,
                rules: &rules,
                names: &names,
                dependencies: None
            }
            .object(&object),
            "the rule names exactly these mods"
        );
        let others = Rules::parse(&mods_rule(&["Mod A", "Mod C"]));
        assert!(
            !Ignores {
                keys: &BTreeSet::new(),
                changed: &empty,
                rules: &others,
                names: &names,
                dependencies: None
            }
            .object(&object)
        );
    }

    #[test]
    fn changed_key_unhides_item_unless_folder_or_rule_still_hides_it() {
        let object = ObjectConflict {
            category: "common/buildings".into(),
            key: "lab".into(),
            definitions: vec![
                Definition {
                    mod_position: 0,
                    file: "common/buildings/a.txt".into(),
                },
                Definition {
                    mod_position: 1,
                    file: "common/buildings/b.txt".into(),
                },
            ],
        };
        let file = FileConflict {
            path: "gfx/icon.dds".into(),
            mods: vec![0, 1],
        };
        let names = vec!["Mod A".to_owned(), "Mod B".to_owned()];
        let rules = Rules::parse("");
        let mut keys: BTreeSet<String> = [object_key("common/buildings", "lab"), file_key("gfx/icon.dds")].into();
        let changed: BTreeSet<String> = [object_key("common/buildings", "lab"), file_key("gfx/icon.dds")].into();

        let ignores = Ignores {
            keys: &keys,
            changed: &changed,
            rules: &rules,
            names: &names,
            dependencies: None,
        };
        assert!(!ignores.object(&object));
        assert!(!ignores.file(&file));

        keys.insert(objects_folder_key("common/buildings"));
        let folder_ignores = Ignores {
            keys: &keys,
            changed: &changed,
            rules: &rules,
            names: &names,
            dependencies: None,
        };
        assert!(folder_ignores.object(&object), "standing folder ignore still applies");

        let rule_ignores = Ignores {
            keys: &BTreeSet::from([file_key("gfx/icon.dds")]),
            changed: &changed,
            rules: &Rules::parse("gfx/**"),
            names: &names,
            dependencies: None,
        };
        assert!(rule_ignores.file(&file), "standing rule ignore still applies");
    }

    fn write_mod_files(root: &Path, files: &[(&str, &[u8])]) {
        for (rel, bytes) in files {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
    }

    fn scan_roots(roots: &[(&str, &str, PathBuf)]) -> Analysis {
        let mut inputs = Vec::new();
        let mut names = Vec::new();
        let mut ids = Vec::new();
        let mut mod_roots = Vec::new();
        for (id, name, dir) in roots {
            ids.push((*id).to_owned());
            names.push((*name).to_owned());
            mod_roots.push(Some(dir.clone()));
            inputs.push(ModInput {
                root: Some(dir.clone()),
                replace_path: Vec::new(),
            });
        }
        let report = conflicts::analyze(&inputs, None);
        let depends_on = vec![BTreeSet::new(); inputs.len()];
        Analysis {
            revision: 1,
            names,
            ids,
            roots: mod_roots,
            report,
            simple: HashMap::new(),
            depends_on,
            vanilla_fios: Vec::new(),
            seconds: 0.0,
        }
    }

    #[test]
    fn detects_file_and_binary_updates_addition_removal_and_ignores_unrelated_changes() {
        let dir = std::env::temp_dir().join(format!("drukhal-scan-diff-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = dir.join("a");
        let b = dir.join("b");
        let c = dir.join("c");
        write_mod_files(
            &a,
            &[
                ("gfx/icon.dds", b"\x00\x01\xffA"),
                ("gfx/other.dds", b"other-a"),
                ("interface/panel.gui", b"gui_a"),
                ("interface/CaseOnly.gui", b"case_a"),
            ],
        );
        write_mod_files(
            &b,
            &[
                ("gfx/icon.dds", b"\x00\x01\xffB"),
                ("gfx/other.dds", b"other-b"),
                ("interface/panel.gui", b"gui_b"),
                ("interface/caseonly.gui", b"case_b"),
            ],
        );
        write_mod_files(&c, &[("common/traits/00.txt", b"t = {}")]);

        let icon_key = file_key("gfx/icon.dds");
        let panel_key = file_key("interface/panel.gui");
        let other_key = file_key("gfx/other.dds");
        let ignored: BTreeSet<String> = [icon_key.clone(), panel_key.clone(), other_key.clone()].into();

        let a1 = scan_roots(&[("mod/a.mod", "Mod A", a.clone()), ("mod/b.mod", "Mod B", b.clone())]);
        let has_case_conflict = a1.report.files.iter().any(|f| f.path.eq_ignore_ascii_case("interface/caseonly.gui"));
        assert_eq!(has_case_conflict, !conflicts::PATHS_CASE_SENSITIVE);
        let baseline = collect_ignored_prints(&a1, &ignored);
        assert!(diff_ignored(&a1, &ignored, &baseline, &baseline).is_empty());

        // Edit an unrelated file and Mod B's binary icon.
        write_mod_files(&a, &[("gfx/unrelated.dds", b"new-unrelated")]);
        write_mod_files(&b, &[("gfx/icon.dds", b"\x00\x01\xffB-v2")]);
        let a2 = scan_roots(&[("mod/a.mod", "Mod A", a.clone()), ("mod/b.mod", "Mod B", b.clone())]);
        let curr2 = collect_ignored_prints(&a2, &ignored);
        let diff2 = diff_ignored(&a2, &ignored, &baseline, &curr2);
        assert_eq!(diff2.get(&icon_key), Some(&vec!["Mod B changed it".to_owned()]));
        assert!(!diff2.contains_key(&other_key), "unrelated file did not touch other.dds");
        assert!(!diff2.contains_key(&panel_key), "unchanged panel.gui is quiet");

        // Third mod starts shipping gfx/other.dds.
        write_mod_files(&c, &[("gfx/other.dds", b"other-c")]);
        let a3 = scan_roots(&[
            ("mod/a.mod", "Mod A", a.clone()),
            ("mod/b.mod", "Mod B", b.clone()),
            ("mod/c.mod", "Mod C", c.clone()),
        ]);
        let curr3 = collect_ignored_prints(&a3, &ignored);
        let diff3 = diff_ignored(&a3, &ignored, &baseline, &curr3);
        assert_eq!(diff3.get(&other_key), Some(&vec!["Mod C now ships this file".to_owned()]));

        // Enabled Mod A removes interface/panel.gui while Mod B and Mod C still conflict over gfx/other.dds.
        std::fs::remove_file(a.join("interface/panel.gui")).unwrap();
        write_mod_files(&c, &[("interface/panel.gui", b"gui_c")]);
        let a4 = scan_roots(&[
            ("mod/a.mod", "Mod A", a.clone()),
            ("mod/b.mod", "Mod B", b.clone()),
            ("mod/c.mod", "Mod C", c.clone()),
        ]);
        let curr4 = collect_ignored_prints(&a4, &ignored);
        let diff4 = diff_ignored(&a4, &ignored, &baseline, &curr4);
        assert_eq!(
            diff4.get(&panel_key),
            Some(&vec!["Mod C now ships this file".to_owned(), "Mod A no longer ships this file".to_owned()])
        );

        // Disabling Mod A while keeping Mod B + Mod C must NOT report Mod A as removed.
        let a5 = scan_roots(&[("mod/b.mod", "Mod B", b.clone()), ("mod/c.mod", "Mod C", c.clone())]);
        let mut baseline_bc_other = baseline.clone();
        baseline_bc_other.insert(
            other_key.clone(),
            vec![
                Print {
                    mod_id: "mod/a.mod".into(),
                    name: "Mod A".into(),
                    file: "gfx/other.dds".into(),
                    hash: file_sha256(&a.join("gfx/other.dds")).unwrap(),
                },
                Print {
                    mod_id: "mod/b.mod".into(),
                    name: "Mod B".into(),
                    file: "gfx/other.dds".into(),
                    hash: file_sha256(&b.join("gfx/other.dds")).unwrap(),
                },
                Print {
                    mod_id: "mod/c.mod".into(),
                    name: "Mod C".into(),
                    file: "gfx/other.dds".into(),
                    hash: file_sha256(&c.join("gfx/other.dds")).unwrap(),
                },
            ],
        );
        let curr5 = collect_ignored_prints(&a5, &ignored);
        let diff5 = diff_ignored(&a5, &ignored, &baseline_bc_other, &curr5);
        assert!(!diff5.contains_key(&other_key), "disabled mod must not trigger removal warning");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn detects_object_edits_winner_flipping_moves_and_legacy_seeding() {
        let dir = std::env::temp_dir().join(format!("drukhal-scan-diff-objects-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = dir.join("a");
        let b = dir.join("b");
        write_mod_files(
            &a,
            &[("common/buildings/01_buildings.txt", b"lab = {\n\tcost = 100\n}\nfarm = {\n\tcost = 50\n}\n")],
        );
        write_mod_files(
            &b,
            &[("common/buildings/02_buildings.txt", b"lab = {\n\tcost = 200\n}\nfarm = {\n\tcost = 80\n}\n")],
        );

        let lab_key = object_key("common/buildings", "lab");
        let farm_key = object_key("common/buildings", "farm");
        let ignored: BTreeSet<String> = [lab_key.clone(), farm_key.clone()].into();

        // Legacy upgrade: baseline starts empty; first scan seeds without flagging.
        let mut baseline = BTreeMap::new();
        let a1 = scan_roots(&[("mod/a.mod", "Mod A", a.clone()), ("mod/b.mod", "Mod B", b.clone())]);
        let curr1 = collect_ignored_prints(&a1, &ignored);
        assert!(seed_missing_ignored_prints(&ignored, &mut baseline, &curr1));
        assert!(!seed_missing_ignored_prints(&ignored, &mut baseline, &curr1));
        assert!(diff_ignored(&a1, &ignored, &baseline, &curr1).is_empty());

        // Editing only `lab` in Mod A triggers `lab` but NOT `farm` in the same file.
        write_mod_files(
            &a,
            &[("common/buildings/01_buildings.txt", b"lab = {\n\tcost = 150\n}\nfarm = {\n\tcost = 50\n}\n")],
        );
        let a2 = scan_roots(&[("mod/a.mod", "Mod A", a.clone()), ("mod/b.mod", "Mod B", b.clone())]);
        let curr2 = collect_ignored_prints(&a2, &ignored);
        let diff2 = diff_ignored(&a2, &ignored, &baseline, &curr2);
        assert_eq!(diff2.get(&lab_key), Some(&vec!["Mod A changed it".to_owned()]));
        assert!(!diff2.contains_key(&farm_key), "editing another object in the same file does not trigger farm");

        // Re-baseline with edited lab, then rename Mod A's file without changing winner (01 -> 01b, still < 02).
        baseline = curr2;
        std::fs::remove_file(a.join("common/buildings/01_buildings.txt")).unwrap();
        write_mod_files(
            &a,
            &[("common/buildings/01b_buildings.txt", b"lab = {\n\tcost = 150\n}\nfarm = {\n\tcost = 50\n}\n")],
        );
        let a3 = scan_roots(&[("mod/a.mod", "Mod A", a.clone()), ("mod/b.mod", "Mod B", b.clone())]);
        let curr3 = collect_ignored_prints(&a3, &ignored);
        assert!(
            diff_ignored(&a3, &ignored, &baseline, &curr3).is_empty(),
            "file move that keeps the same winner is not flagged"
        );

        // Now move Mod A's file past 02_buildings.txt -> 99_buildings.txt, flipping winner from Mod B to Mod A!
        std::fs::remove_file(a.join("common/buildings/01b_buildings.txt")).unwrap();
        write_mod_files(
            &a,
            &[("common/buildings/99_buildings.txt", b"lab = {\n\tcost = 150\n}\nfarm = {\n\tcost = 50\n}\n")],
        );
        let a4 = scan_roots(&[("mod/a.mod", "Mod A", a.clone()), ("mod/b.mod", "Mod B", b.clone())]);
        let curr4 = collect_ignored_prints(&a4, &ignored);
        let diff4 = diff_ignored(&a4, &ignored, &baseline, &curr4);
        assert_eq!(
            diff4.get(&lab_key),
            Some(&vec!["Mod A moved it to common/buildings/99_buildings.txt".to_owned()])
        );
        assert_eq!(
            diff4.get(&farm_key),
            Some(&vec!["Mod A moved it to common/buildings/99_buildings.txt".to_owned()])
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn case_only_rename_detects_ascii_winner_flip() {
        let dir = std::env::temp_dir().join(format!("drukhal-scan-ascii-flip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = dir.join("a");
        let b = dir.join("b");
        write_mod_files(&a, &[("common/buildings/zz_override.txt", b"lab = {\n\tcost = 100\n}\n")]);
        write_mod_files(&b, &[("common/buildings/a_vanilla.txt", b"lab = {\n\tcost = 200\n}\n")]);

        let lab_key = object_key("common/buildings", "lab");
        let ignored: BTreeSet<String> = [lab_key.clone()].into();
        let a1 = scan_roots(&[("mod/a.mod", "Mod A", a.clone()), ("mod/b.mod", "Mod B", b.clone())]);
        let baseline = collect_ignored_prints(&a1, &ignored);

        // Renaming `zz_override.txt` -> `ZZ_override.txt` moves it before `a_vanilla.txt` in ASCII order,
        // flipping the LIOS winner from Mod A to Mod B!
        std::fs::remove_file(a.join("common/buildings/zz_override.txt")).unwrap();
        write_mod_files(&a, &[("common/buildings/ZZ_override.txt", b"lab = {\n\tcost = 100\n}\n")]);
        let a2 = scan_roots(&[("mod/a.mod", "Mod A", a.clone()), ("mod/b.mod", "Mod B", b.clone())]);
        let curr2 = collect_ignored_prints(&a2, &ignored);
        let diff = diff_ignored(&a2, &ignored, &baseline, &curr2);
        assert_eq!(diff.get(&lab_key), Some(&vec!["Mod A moved it to common/buildings/ZZ_override.txt".to_owned()]));

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
