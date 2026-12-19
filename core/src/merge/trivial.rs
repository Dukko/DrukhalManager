//! Conflicts that don't need a model to merge: every mod ships the same
//! version, or only one version differs from the base game, so taking it
//! keeps every mod's changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::conflicts::Report;
use super::patch::fingerprint;
use super::scan_cache::ScanCache;
use super::source::{self, Source};
use crate::paradox::script::{self, Entry, Op, Value};

/// A version that can be used as the merge as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// Index into the mods' versions of the one to use.
    pub index: usize,
    /// Why, for the player.
    pub reason: String,
}

/// An object merged without AI (either a single winning version or a clean
/// deterministic field-level Smart Merge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoMerge {
    pub text: String,
    pub reason: String,
}

/// Resolves an object conflict without AI, first checking whole-version rules
/// ([`resolve_for`]) and then attempting a conflict-free field-level Smart Merge.
pub fn resolve_or_smart_merge(category: &str, key: &str, vanilla: Option<&Source>, sources: &[Source], has_replace_path: bool) -> Option<AutoMerge> {
    if let Some(r) = resolve_for(category, vanilla, sources, has_replace_path) {
        return Some(AutoMerge {
            text: sources[r.index].text.clone(),
            reason: r.reason,
        });
    }
    let merged = super::smart_merge::merge_clean(category, key, vanilla, sources, has_replace_path)?;
    Some(AutoMerge {
        text: merged,
        reason: t!("Disjoint fields auto-merged without AI"),
    })
}

/// Picks the version to use when no real merge is needed. `sources` are the
/// mods' versions in load order.
pub fn resolve(vanilla: Option<&Source>, sources: &[Source]) -> Option<Resolved> {
    resolve_for("", vanilla, sources, false)
}

/// Like [`resolve`], also taking the conflict `category` and whether a mod's
/// `replace_path` covers it (ignoring `vanilla` as a base).
pub fn resolve_for(category: &str, vanilla: Option<&Source>, sources: &[Source], has_replace_path: bool) -> Option<Resolved> {
    let vanilla = if has_replace_path { None } else { vanilla };
    let prints: Vec<String> = sources.iter().map(|s| print(&s.text)).collect();
    let last = prints.len().checked_sub(1)?;
    let base = vanilla.map(|v| print(&v.text));
    if prints.iter().all(|p| *p == prints[0]) {
        let reason = if base.as_ref() == Some(&prints[0]) {
            t!("Every mod's version matches the base game")
        } else {
            t!("Every mod ships the same version")
        };
        return Some(Resolved { index: last, reason });
    }
    if category == "localisation" {
        return Some(Resolved {
            index: last,
            reason: tf!("Localisation override: {name} wins (last loaded)", name = &sources[last].label),
        });
    }
    let base = base?;
    let changed: Vec<usize> = (0..prints.len()).filter(|&i| prints[i] != base).collect();
    let &newest = changed.last()?;
    if changed.iter().all(|&i| prints[i] == prints[newest]) {
        let mut names: Vec<&str> = changed.iter().map(|&i| sources[i].label.as_str()).collect();
        names.dedup();
        let reason = match names[..] {
            [one] => tf!("Only {name} changed it from the base game", name = one),
            _ => tf!("Only {names} changed it from the base game, in the same way", names = join(&names)),
        };
        return Some(Resolved { index: newest, reason });
    }
    superset_resolution(vanilla, sources, &prints, &changed)
}

/// Resolves without AI when one changed mod includes all additions, edits, and
/// deletions of the other changed mods relative to `vanilla`, plus strictly
/// more changes.
fn superset_resolution(vanilla: Option<&Source>, sources: &[Source], prints: &[String], changed: &[usize]) -> Option<Resolved> {
    if changed.len() < 2 {
        return None;
    }
    let vanilla_entries = script::parse(&vanilla?.text).ok()?;
    let vanilla_leaves = strict_leaves(&vanilla_entries);

    let mut deltas = Vec::with_capacity(changed.len());
    for &idx in changed {
        let entries = script::parse(&sources[idx].text).ok()?;
        let leaves = strict_leaves(&entries);
        let delta = Delta::between(&vanilla_leaves, &leaves);
        if delta.size == 0 {
            return None;
        }
        deltas.push(delta);
    }

    for cand in (0..changed.len()).rev() {
        let is_superset_of_all = deltas
            .iter()
            .enumerate()
            .all(|(j, d)| j == cand || (d.is_subset_of(&deltas[cand]) && (d.size < deltas[cand].size || prints[changed[j]] == prints[changed[cand]])));
        let strictly_larger = deltas.iter().enumerate().any(|(j, d)| j != cand && d.size < deltas[cand].size);
        if is_superset_of_all && strictly_larger {
            let idx = changed[cand];
            return Some(Resolved {
                index: idx,
                reason: tf!("{name} includes all changes from the other mods", name = &sources[idx].label),
            });
        }
    }
    None
}

struct Delta {
    added: HashMap<String, usize>,
    removed: HashMap<String, usize>,
    size: usize,
}

impl Delta {
    fn between(vanilla: &HashMap<String, usize>, mod_leaves: &HashMap<String, usize>) -> Self {
        let mut added = HashMap::new();
        let mut removed = HashMap::new();
        let mut size = 0usize;
        for (k, &m_count) in mod_leaves {
            let v_count = vanilla.get(k).copied().unwrap_or(0);
            if m_count > v_count {
                let diff = m_count - v_count;
                added.insert(k.clone(), diff);
                size += diff;
            }
        }
        for (k, &v_count) in vanilla {
            let m_count = mod_leaves.get(k).copied().unwrap_or(0);
            if v_count > m_count {
                let diff = v_count - m_count;
                removed.insert(k.clone(), diff);
                size += diff;
            }
        }
        Self { added, removed, size }
    }

    fn is_subset_of(&self, other: &Self) -> bool {
        let sub = |a: &HashMap<String, usize>, b: &HashMap<String, usize>| a.iter().all(|(k, &count)| b.get(k).copied().unwrap_or(0) >= count);
        sub(&self.added, &other.added) && sub(&self.removed, &other.removed)
    }
}

fn op_str(op: Op) -> &'static str {
    match op {
        Op::Eq => "=",
        Op::Lt => "<",
        Op::Gt => ">",
        Op::Le => "<=",
        Op::Ge => ">=",
        Op::Ne => "!=",
        Op::SafeEq => "?=",
    }
}

fn strict_leaves(entries: &[Entry]) -> HashMap<String, usize> {
    let mut out = HashMap::new();
    strict_leaves_at("", entries, &mut out);
    out
}

fn strict_leaves_at(prefix: &str, entries: &[Entry], out: &mut HashMap<String, usize>) {
    let join = |key: &str| {
        if prefix.is_empty() { key.to_owned() } else { format!("{prefix}/{key}") }
    };
    for entry in entries {
        match entry {
            Entry::Assign { key, op, value } => {
                let op = op_str(*op);
                match value {
                    Value::Scalar(v) => {
                        let path = join(key);
                        let sig = format!("{path}{op}{}", v.trim().trim_matches('"'));
                        *out.entry(sig).or_insert(0) += 1;
                    }
                    Value::Block(inner) => {
                        let lower = key.to_ascii_lowercase();
                        let segment = if matches!(lower.as_str(), "and" | "or" | "not" | "nand" | "nor") {
                            lower.as_str()
                        } else {
                            key.as_str()
                        };
                        let path = join(segment);
                        *out.entry(format!("{path}{op}{{}}")).or_insert(0) += 1;
                        strict_leaves_at(&path, inner, out);
                    }
                }
            }
            Entry::Item(Value::Scalar(s)) => {
                let sig = format!("{prefix}[]={}", s.trim().trim_matches('"'));
                *out.entry(sig).or_insert(0) += 1;
            }
            Entry::Item(Value::Block(inner)) => {
                let next = format!("{prefix}[]");
                *out.entry(format!("{next}={{}}")).or_insert(0) += 1;
                strict_leaves_at(&next, inner, out);
            }
        }
    }
}

/// The object conflicts in `report` that need no AI, by index, with the
/// reason. `roots` and `names` are by scanned position. Reads each file once
/// and each game folder once; slow parts of a big load order, so run it off
/// the main thread.
#[cfg(test)]
pub fn simple_conflicts(report: &Report, roots: &[Option<PathBuf>], names: &[String], game_dir: Option<&Path>) -> HashMap<usize, String> {
    simple_conflicts_cached(report, roots, names, game_dir, None, &mut ScanCache::default())
}

/// Like `simple_conflicts`, taking the verdicts `cache` has for conflicts
/// whose files haven't changed, and keeping the new ones. `game_version`
/// stands for the base game's files; without it nothing is cached, unless
/// there's no game to compare with either.
pub fn simple_conflicts_cached(
    report: &Report,
    roots: &[Option<PathBuf>],
    names: &[String],
    game_dir: Option<&Path>,
    game_version: Option<&str>,
    cache: &mut ScanCache,
) -> HashMap<usize, String> {
    let game = match (game_dir, game_version) {
        (None, _) => Some("none"),
        (Some(_), version) => version,
    };
    let mut simple = HashMap::new();
    // Each conflict's fingerprint, for those to work out.
    let mut prints: HashMap<usize, String> = HashMap::new();
    let mut by_category: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, c) in report.objects.iter().enumerate() {
        let print = game.and_then(|game| {
            let paths: Option<Vec<PathBuf>> = c.definitions.iter().map(|d| Some(roots.get(d.mod_position)?.as_ref()?.join(&d.file))).collect();
            let paths = paths?;
            let definitions: Vec<(&str, &str, &Path)> = c
                .definitions
                .iter()
                .zip(&paths)
                .map(|(d, p)| (names[d.mod_position].as_str(), d.file.as_str(), p.as_path()))
                .collect();
            cache.conflict_print(&c.category, &c.key, game, &definitions)
        });
        if let Some(print) = print {
            if let Some(verdict) = cache.verdict(&print) {
                simple.extend(verdict.map(|reason| (i, reason)));
                continue;
            }
            prints.insert(i, print);
        }
        by_category.entry(c.category.as_str()).or_default().push(i);
    }
    // Each file parsed once: its objects by key.
    let mut files: HashMap<(PathBuf, &str), HashMap<String, String>> = HashMap::new();
    for (category, indices) in by_category {
        let has_replace = !report.replace_path_mods(category).is_empty();
        let keys: Vec<String> = indices.iter().map(|&i| report.objects[i].key.clone()).collect();
        let vanilla = if has_replace {
            HashMap::new()
        } else {
            game_dir.map(|dir| source::vanilla_many(dir, category, &keys)).unwrap_or_default()
        };
        'objects: for i in indices {
            let c = &report.objects[i];
            let mut sources = Vec::new();
            for d in &c.definitions {
                let Some(root) = roots.get(d.mod_position).cloned().flatten() else {
                    continue 'objects;
                };
                let path = root.join(&d.file);
                let objects = files.entry((path.clone(), category)).or_insert_with(|| {
                    std::fs::read(&path)
                        .map(|b| source::index(category, &String::from_utf8_lossy(&b)))
                        .unwrap_or_default()
                });
                let Some(text) = objects.get(&c.key).cloned() else {
                    continue 'objects;
                };
                sources.push(Source {
                    label: names[d.mod_position].clone(),
                    file: d.file.clone(),
                    text,
                });
            }
            let reason = resolve_or_smart_merge(category, &c.key, vanilla.get(&c.key), &sources, has_replace).map(|r| r.reason);
            if let Some(print) = prints.remove(&i) {
                cache.set_verdict(print, reason.clone());
            }
            if let Some(reason) = reason {
                simple.insert(i, reason);
            }
        }
    }
    simple
}

fn join(names: &[&str]) -> String {
    match names {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.join(""),
    }
}

/// A fingerprint that ignores formatting and comments.
fn print(text: &str) -> String {
    let stripped: String = text.lines().map(strip_comment).collect::<Vec<_>>().join("\n");
    fingerprint(&stripped)
}

/// The line without its `#` comment; a `#` inside quotes is text.
fn strip_comment(line: &str) -> &str {
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted => return &line[..i],
            _ => {}
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(label: &str, text: &str) -> Source {
        Source {
            label: label.into(),
            file: "f.txt".into(),
            text: text.into(),
        }
    }

    #[test]
    fn takes_the_only_changed_version() {
        let v = src("Vanilla", "x = { cost = 100 }");
        let a = src("A", "x = {\n\tcost = 100 # same, reformatted\n}");
        let b = src("B", "x = { cost = 50 }");
        let c = src("C", "x = { cost = 100 }");
        assert_eq!(
            resolve(Some(&v), &[a.clone(), b.clone(), c]),
            Some(Resolved {
                index: 1,
                reason: "Only B changed it from the base game".into()
            })
        );
        // Two mods making the same change.
        let b2 = src("B2", "x = { cost = 50 } # cheaper");
        assert_eq!(
            resolve(Some(&v), &[b.clone(), a.clone(), b2]).unwrap(),
            Resolved {
                index: 2,
                reason: "Only B and B2 changed it from the base game, in the same way".into()
            }
        );
        // Two different changes need a real merge.
        assert_eq!(resolve(Some(&v), &[b, src("D", "x = { cost = 70 }")]), None);
    }

    #[test]
    fn finds_simple_conflicts_in_a_report() {
        use crate::merge::conflicts::{Definition, ObjectConflict};
        let root = std::env::temp_dir().join(format!("drukhal-simple-{}", std::process::id()));
        let (game, a, b) = (root.join("game"), root.join("a"), root.join("b"));
        for (dir, text) in [
            (&game, "x = { cost = 1 }\ny = { cost = 1 }"),
            (&a, "x = { cost = 1 }\ny = { cost = 2 }"),
            (&b, "x = { cost = 3 }\ny = { cost = 4 }"),
        ] {
            std::fs::create_dir_all(dir.join("common/things")).unwrap();
            std::fs::write(dir.join("common/things/t.txt"), text).unwrap();
        }
        let conflict = |key: &str| ObjectConflict {
            category: "common/things".into(),
            key: key.into(),
            definitions: vec![
                Definition {
                    mod_position: 0,
                    file: "common/things/t.txt".into(),
                },
                Definition {
                    mod_position: 1,
                    file: "common/things/t.txt".into(),
                },
            ],
        };
        let report = Report {
            files: vec![],
            objects: vec![conflict("x"), conflict("y")],
            errors: vec![],
            skipped: vec![],
            ..Default::default()
        };
        let simple = simple_conflicts(&report, &[Some(a), Some(b)], &["A".into(), "B".into()], Some(&game));
        assert_eq!(simple.get(&0).map(String::as_str), Some("Only B changed it from the base game"));
        assert!(!simple.contains_key(&1), "both changed y differently");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Times the check on the real enabled mods.
    /// `cargo test time_simple -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn time_simple_conflicts_on_real_mods() {
        let home = crate::platform::home_dir();
        let user = crate::paradox::steam::stellaris_user_dir();
        let workshop = crate::paradox::steam::workshop_dirs(&home, 281990);
        let mods = crate::mods::discover(&user, &workshop).unwrap();
        let enabled: Vec<_> = mods
            .iter()
            .filter(|m| m.load_position.is_some() && !crate::merge::patch::is_patch(&m.id))
            .collect();
        let mut inputs: Vec<_> = enabled
            .iter()
            .map(|m| crate::merge::conflicts::ModInput {
                root: m.content.clone(),
                replace_path: m.descriptor.replace_path.clone(),
            })
            .collect();
        // As the scan does: zipped mods are read from an unpacked copy.
        for input in &mut inputs {
            if let Some(root) = &input.root
                && let Ok(files) = crate::mods::archive::files(root)
            {
                input.root = Some(files);
            }
        }
        let names: Vec<String> = enabled.iter().map(|m| m.descriptor.name.clone()).collect();
        let game = crate::paradox::game::find(&crate::paradox::steam::library_folders(&home));
        let (dir, version) = (game.as_ref().map(|g| g.dir.clone()), game.and_then(|g| g.version));
        let roots: Vec<_> = inputs.iter().map(|i| i.root.clone().filter(|r| r.is_dir())).collect();
        // Cold, then again with what the first run cached.
        let mut cache = ScanCache::default();
        let mut results = Vec::new();
        for run in ["cold", "cached"] {
            let start = std::time::Instant::now();
            let report = crate::merge::conflicts::analyze_cached(&inputs, None, &mut cache);
            println!("{run} scan: {:?}, {} object conflicts", start.elapsed(), report.objects.len());
            let start = std::time::Instant::now();
            let simple = simple_conflicts_cached(&report, &roots, &names, dir.as_deref(), version.as_deref(), &mut cache);
            println!("{run} simple check: {:?}, {} of {} simple", start.elapsed(), simple.len(), report.objects.len());
            results.push((report.files, report.objects, report.errors, simple));
        }
        assert!(results[0] == results[1], "the cache changed what was found");
        let path = std::env::temp_dir().join(format!("drukhal-scan-cache-size-{}.json", std::process::id()));
        let start = std::time::Instant::now();
        cache.save(&path).unwrap();
        println!("cache: {} KB, saved in {:?}", std::fs::metadata(&path).unwrap().len() / 1024, start.elapsed());
        let start = std::time::Instant::now();
        ScanCache::load(&path);
        println!("loaded in {:?}", start.elapsed());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn takes_identical_versions() {
        let a = src("A", "x = { y = \"#1\" }");
        let b = src("B", "x = {\n y = \"#1\"\n}");
        assert_eq!(resolve(None, &[a.clone(), b.clone()]).unwrap().reason, "Every mod ships the same version");
        assert_eq!(resolve(Some(&a), &[a.clone(), b]).unwrap().reason, "Every mod's version matches the base game");
        assert_eq!(resolve(None, &[a, src("C", "x = { y = \"#2\" }")]), None, "different without a base to compare");
        assert_eq!(resolve(None, &[]), None);
    }

    #[test]
    fn resolves_strict_superset_without_ai() {
        let v = src("Vanilla", "b = { cost = 100 tier = 1 }");
        let a = src("A", "b = { cost = 50 tier = 1 }");
        let b = src("B", "b = { cost = 50 tier = 2 }");
        let r = resolve_for("common/buildings", Some(&v), &[a.clone(), b.clone()], false).unwrap();
        assert_eq!(r.index, 1);
        assert!(r.reason.contains("B"), "expected superset reason: {}", r.reason);

        // Conflicting edits to the same key cannot be resolved as a superset.
        let c = src("C", "b = { cost = 75 tier = 2 }");
        assert_eq!(resolve_for("common/buildings", Some(&v), &[a, c], false), None);
    }

    #[test]
    fn resolves_localisation_as_last_override() {
        let a = src("Mod A", "a:0 \"First\"");
        let b = src("Mod B", "a:0 \"Second\"");
        let r = resolve_for("localisation", None, &[a, b], false).unwrap();
        assert_eq!(r.index, 1);
        assert!(r.reason.contains("Mod B"), "{}", r.reason);
    }

    #[test]
    fn replace_path_ignores_vanilla_base() {
        let v = src("Vanilla", "b = { cost = 100 }");
        let a = src("Mod A", "b = { cost = 100 }");
        let b = src("Mod B", "b = { cost = 50 }");
        // Without replace_path, A matches vanilla so only B changed it.
        assert!(resolve_for("common/buildings", Some(&v), &[a.clone(), b.clone()], false).is_some());
        // With replace_path, vanilla is ignored so A vs B is a real conflict.
        assert_eq!(resolve_for("common/buildings", Some(&v), &[a, b], true), None);
    }

    #[test]
    fn superset_resolution_respects_identifier_case() {
        let v = src("Vanilla", "fx = { cost = 100 }");
        let a = src("Mod A", "fx = { cost = 50 has_country_flag = MyFlag }");
        let b = src("Mod B", "fx = { cost = 50 has_country_flag = myflag tier = 2 }");
        assert_eq!(
            resolve_for("common/buildings", Some(&v), &[a, b], false),
            None,
            "myflag must not be treated as a superset of MyFlag"
        );
    }

    #[test]
    fn superset_resolution_respects_deletions() {
        let v = src("Vanilla", "b = { cost = 100 tier = 1 }");
        // Mod A deletes `tier = 1`; Mod B keeps `tier = 1` and adds `extra = 2`.
        let a = src("Mod A", "b = { cost = 50 }");
        let b = src("Mod B", "b = { cost = 50 tier = 1 extra = 2 }");
        assert_eq!(
            resolve_for("common/buildings", Some(&v), &[a.clone(), b], false),
            None,
            "must not drop Mod A's deletion as a superset"
        );

        // Mod B also deletes `tier = 1` AND adds `extra = 2` -> strict superset of A.
        let b_also_deletes = src("Mod B", "b = { cost = 50 extra = 2 }");
        let res = resolve_for("common/buildings", Some(&v), &[a, b_also_deletes], false).unwrap();
        assert_eq!(res.index, 1);
    }

    #[test]
    fn superset_resolution_respects_comparison_operators() {
        let v = src("Vanilla", "t = { trigger = { years_passed = 10 } }");
        let lt = src("Mod A", "t = { trigger = { years_passed < 10 } }");
        let gt = src("Mod B", "t = { trigger = { years_passed > 10 extra = 1 } }");
        assert_eq!(resolve_for("common/decisions", Some(&v), &[lt, gt], false), None);

        let ge = src("Mod A", "t = { trigger = { years_passed >= 10 } }");
        let gt2 = src("Mod B", "t = { trigger = { years_passed > 10 extra = 1 } }");
        assert_eq!(resolve_for("common/decisions", Some(&v), &[ge, gt2], false), None);

        let safe_eq = src("Mod A", "t = { trigger = { owner ?= root } }");
        let eq = src("Mod B", "t = { trigger = { owner = root extra = 1 } }");
        assert_eq!(resolve_for("common/decisions", Some(&v), &[safe_eq, eq], false), None);
    }

    #[test]
    fn superset_resolution_distinguishes_and_from_or_blocks() {
        let v = src("Vanilla", "d = { potential = { is_ai = no } }");
        let a_or = src("Mod A", "d = { potential = { OR = { has_ethic = a has_ethic = b } } }");
        let b_and = src("Mod B", "d = { potential = { AND = { has_ethic = a has_ethic = b has_ethic = c } } }");
        assert_eq!(resolve_for("common/decisions", Some(&v), &[a_or, b_and], false), None);
    }
}
