//! Resolved Game Encyclopedia catalog built across vanilla and enabled mods
//! in real Stellaris VFS load order (respecting FIOS/LIOS, `replace_path`, and
//! active merged patches).
//!
//! Adapted from Codex: Stellaris `catalog/`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

pub mod categories;
pub mod loca;
pub mod parser;
pub mod tech_tree;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::merge::conflicts;
use crate::merge::source;
use crate::mods::{Mod, archive};
use crate::paradox::script::{self, Entry, Value};

/// One resolved game entity with provenance across vanilla and enabled mods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: String,
    pub category: String,
    pub folder: String,
    pub display_name: String,
    pub description: String,
    pub winner_mod: String,
    pub winner_file: String,
    pub is_vanilla: bool,
    pub overridden_by: Vec<String>,
    pub summary_fields: Vec<(String, String)>,
    pub raw_script: String,
    pub source_files: Vec<(String, String)>,
}

/// Complete resolved Encyclopedia snapshot for a load order.
#[derive(Debug, Clone, Default)]
pub struct CatalogIndex {
    pub categories: Vec<(String, String, usize)>,
    pub entries: Vec<CatalogEntry>,
    pub loca: loca::LocaMap,
    pub global_vars: HashMap<String, String>,
    pub tech_graph: tech_tree::TechGraph,
}

impl CatalogIndex {
    pub fn entries_in<'a>(&'a self, category_id: &'a str) -> impl Iterator<Item = &'a CatalogEntry> + 'a {
        self.entries.iter().filter(move |e| e.category == category_id)
    }
}

struct Layer {
    index: usize,
    name: String,
    root: PathBuf,
    is_vanilla: bool,
    replace_paths: Vec<String>,
}

fn walk_files(root: &Path, sub: &str, out: &mut Vec<String>) {
    let start = root.join(sub);
    if !start.is_dir() {
        return;
    }
    let mut stack = vec![start];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file()
                && let Ok(rel) = p.strip_prefix(root)
            {
                let rel_s = rel.to_string_lossy().replace('\\', "/");
                if rel_s.ends_with(".txt") || rel_s.ends_with(".yml") {
                    out.push(rel_s);
                }
            }
        }
    }
}

fn folder_of(rel: &str) -> String {
    match rel.rsplit_once('/') {
        Some((dir, _)) => dir.to_owned(),
        None => String::new(),
    }
}

fn is_catalog_script(rel: &str) -> bool {
    let lc = rel.to_ascii_lowercase();
    lc.ends_with(".txt") && (lc.starts_with("common/") || lc.starts_with("events/")) && !lc.starts_with("common/defines/")
}

#[derive(Clone)]
struct DefSite {
    layer_idx: usize,
    layer_name: String,
    is_vanilla: bool,
    root: PathBuf,
    file: String,
}

fn winner_index(folder: &str, sites: &[DefSite]) -> usize {
    let fios = conflicts::is_fios(folder);
    let mut best = 0usize;
    for (idx, site) in sites.iter().enumerate().skip(1) {
        let a = &sites[best];
        let b = site;
        let cmp = conflicts::file_stem(&b.file)
            .cmp(conflicts::file_stem(&a.file))
            .then_with(|| b.layer_idx.cmp(&a.layer_idx));
        let b_wins = if fios {
            conflicts::file_stem(&b.file)
                .cmp(conflicts::file_stem(&a.file))
                .then_with(|| a.layer_idx.cmp(&b.layer_idx))
                .is_lt()
        } else {
            cmp.is_gt()
        };
        if b_wins {
            best = idx;
        }
    }
    best
}

/// Builds a resolved [`CatalogIndex`] across optional vanilla `game_dir` and
/// the enabled mods in load order.
pub fn build_catalog(mods: &[Mod], enabled: &[usize], game_dir: Option<&Path>, language: &str) -> CatalogIndex {
    let mut layers: Vec<Layer> = Vec::new();
    if let Some(dir) = game_dir
        && dir.is_dir()
    {
        layers.push(Layer {
            index: 0,
            name: "Vanilla".to_owned(),
            root: dir.to_path_buf(),
            is_vanilla: true,
            replace_paths: Vec::new(),
        });
    }
    for &idx in enabled {
        let Some(m) = mods.get(idx) else { continue };
        let Some(mut root) = m.content.clone() else { continue };
        if let Ok(unpacked) = archive::files(&root) {
            root = unpacked;
        }
        if !root.is_dir() {
            continue;
        }
        layers.push(Layer {
            index: layers.len() + 1,
            name: crate::mods::display_name(m).to_owned(),
            root,
            is_vanilla: false,
            replace_paths: m.descriptor.replace_path.clone(),
        });
    }

    // Resolve VFS active files honoring `replace_path` and last-layer-wins for identical paths.
    let mut active_files: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for (li, layer) in layers.iter().enumerate() {
        for rp in &layer.replace_paths {
            let norm = rp.trim_matches('/');
            active_files.retain(|k, (owner, _)| *owner == li || !conflicts::is_under(k, norm));
        }
        let mut rels = Vec::new();
        walk_files(&layer.root, "common", &mut rels);
        walk_files(&layer.root, "events", &mut rels);
        walk_files(&layer.root, "localisation", &mut rels);
        for rel in rels {
            active_files.insert(conflicts::vfs_path_key(&rel), (li, rel));
        }
    }

    // Build localisation map.
    let yml_inputs: Vec<(usize, &Path, String)> = active_files
        .values()
        .filter(|(_, rel)| rel.to_ascii_lowercase().ends_with(".yml"))
        .map(|(li, rel)| (layers[*li].index, layers[*li].root.as_path(), rel.clone()))
        .collect();
    let loca = loca::build_loca_map(&yml_inputs, language);

    // Index objects and global scripted variables from active `.txt` files.
    let mut global_vars: HashMap<String, String> = HashMap::new();
    let mut definitions: BTreeMap<(String, String), Vec<DefSite>> = BTreeMap::new();
    let mut var_sites: Vec<(String, DefSite)> = Vec::new();
    let mut file_cache: HashMap<(usize, String), String> = HashMap::new();

    for (li, rel) in active_files.values() {
        if !is_catalog_script(rel) {
            continue;
        }
        let folder = folder_of(rel);
        let layer = &layers[*li];
        let Ok(bytes) = std::fs::read(layer.root.join(rel)) else { continue };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if let Ok(parsed) = script::parse(&text) {
            for entry in parsed {
                if folder.eq_ignore_ascii_case("common/scripted_variables")
                    && let Entry::Assign {
                        key, value: Value::Scalar(v), ..
                    } = &entry
                    && key.starts_with('@')
                {
                    var_sites.push((
                        format!("{key}={v}"),
                        DefSite {
                            layer_idx: layer.index,
                            layer_name: layer.name.clone(),
                            is_vanilla: layer.is_vanilla,
                            root: layer.root.clone(),
                            file: rel.clone(),
                        },
                    ));
                    continue;
                }
                if let Some(key) = conflicts::object_key_for_entry(&folder, &entry) {
                    definitions.entry((folder.clone(), key)).or_default().push(DefSite {
                        layer_idx: layer.index,
                        layer_name: layer.name.clone(),
                        is_vanilla: layer.is_vanilla,
                        root: layer.root.clone(),
                        file: rel.clone(),
                    });
                }
            }
            file_cache.insert((*li, rel.clone()), text);
        }
    }

    // Resolve global scripted variables (FIOS).
    var_sites.sort_by(|a, b| {
        conflicts::file_stem(&a.1.file)
            .cmp(conflicts::file_stem(&b.1.file))
            .then_with(|| a.1.layer_idx.cmp(&b.1.layer_idx))
    });
    for (kv, _) in var_sites {
        if let Some((k, v)) = kv.split_once('=') {
            global_vars.entry(k.to_owned()).or_insert_with(|| v.to_owned());
        }
    }

    // Materialize winning entries with provenance.
    let mut entries = Vec::with_capacity(definitions.len());
    let mut cat_counts: HashMap<String, usize> = HashMap::new();
    let layer_index_by_root: HashMap<PathBuf, usize> = layers.iter().enumerate().map(|(i, l)| (l.root.clone(), i)).collect();

    for ((folder, id), sites) in definitions {
        let win_idx = winner_index(&folder, &sites);
        let winner = &sites[win_idx];
        let mut overridden_by = Vec::new();
        let mut seen_losers = HashSet::new();
        for (i, s) in sites.iter().enumerate() {
            if i != win_idx && s.layer_name != winner.layer_name && seen_losers.insert(s.layer_name.clone()) {
                overridden_by.push(s.layer_name.clone());
            }
        }
        let raw_script = layer_index_by_root
            .get(&winner.root)
            .and_then(|li| file_cache.get(&(*li, winner.file.clone())))
            .and_then(|text| source::extract(&folder, &id, text))
            .unwrap_or_default();
        let summary_fields = parser::extract_summary_fields(&raw_script, &global_vars);
        let (display_name, description) = loca.resolve_entity(&folder, &id);
        let category = categories::category_id_for_folder(&folder);
        *cat_counts.entry(category.clone()).or_insert(0) += 1;

        entries.push(CatalogEntry {
            id,
            category,
            folder,
            display_name,
            description,
            winner_mod: winner.layer_name.clone(),
            winner_file: winner.file.clone(),
            is_vanilla: winner.is_vanilla,
            overridden_by,
            summary_fields,
            raw_script,
            source_files: sites.into_iter().map(|s| (s.layer_name, s.file)).collect(),
        });
    }

    let tech_graph = tech_tree::build_tech_graph(&entries, &loca, &global_vars);

    let mut categories_out: Vec<(String, String, usize)> = Vec::new();
    let mut seen_cats = HashSet::new();
    for def in categories::CURATED_CATEGORIES {
        let count = cat_counts.get(def.id).copied().unwrap_or(0);
        if count > 0 || def.id == "technology" {
            categories_out.push((def.id.to_owned(), def.name.to_owned(), count));
            seen_cats.insert(def.id.to_owned());
        }
    }
    let mut generic: Vec<(String, usize)> = cat_counts.into_iter().filter(|(k, _)| !seen_cats.contains(k)).collect();
    generic.sort_by(|a, b| a.0.cmp(&b.0));
    for (folder, count) in generic {
        categories_out.push((folder.clone(), folder, count));
    }

    CatalogIndex {
        categories: categories_out,
        entries,
        loca,
        global_vars,
        tech_graph,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::{Descriptor, Source};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!("drukhal-cat-{name}-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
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

    #[test]
    fn resolves_winner_provenance_loca_and_tech_graph() {
        let tmp = TempDir::new("resolve");
        let vanilla = tmp.path().join("vanilla");
        let mod_a = tmp.path().join("mod_a");

        write(&vanilla, "common/buildings/00_b.txt", "b_lab = { cost = 100 }\n");
        write(&vanilla, "common/technology/00_t.txt", "tech_lasers = { area = physics tier = 0 cost = 500 }\n");
        write(&vanilla, "localisation/english/00_l_english.yml", "l_english:\n tech_lasers:0 \"Lasers\"\n");
        write(&mod_a, "common/buildings/01_mod.txt", "b_lab = { cost = 250 }\n");

        let mods = vec![Mod {
            id: "mod/a.mod".into(),
            descriptor: Descriptor {
                name: "Rebalance".into(),
                ..Descriptor::default()
            },
            content: Some(mod_a),
            source: Source::Local,
            load_position: Some(0),
            error: None,
            steam: None,
            requires: Vec::new(),
        }];

        let idx = build_catalog(&mods, &[0], Some(&vanilla), "english");
        let lab = idx.entries.iter().find(|e| e.id == "b_lab").unwrap();
        assert_eq!(lab.winner_mod, "Rebalance");
        assert!(!lab.is_vanilla);
        assert_eq!(lab.overridden_by, vec!["Vanilla"]);
        assert!(lab.raw_script.contains("cost = 250"));

        let laser = idx.tech_graph.nodes.get("tech_lasers").unwrap();
        assert_eq!(laser.name, "Lasers");
        assert_eq!(laser.tier, Some(0));
    }
}
