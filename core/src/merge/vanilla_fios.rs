//! Detects single-mod edits to vanilla objects in FIOS (first-in, only-served)
//! folders where the mod's filename sorts *after* vanilla's, so vanilla silently
//! wins and the mod's change never takes effect.
//!
//! Adapted from Codex: Stellaris `index/resolver.py` & `validate/baseline.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use super::conflicts::{self, Report};
use super::source;

/// A mod object in a FIOS folder silently beaten by vanilla's earlier filename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VanillaWinsFios {
    pub mod_position: usize,
    pub mod_id: String,
    pub mod_name: String,
    pub category: String,
    pub key: String,
    pub mod_file: String,
    pub vanilla_file: String,
}

/// Scans vanilla files in every FIOS category referenced by `report.defined`
/// (skipping categories covered by `replace_path`) and reports objects where
/// the winning mod definition sorts after vanilla's first definition without
/// shadowing vanilla's relative path at the VFS layer.
pub fn find(report: &Report, ids: &[String], names: &[String], game_dir: &Path) -> Vec<VanillaWinsFios> {
    let mut categories: BTreeMap<String, ()> = BTreeMap::new();
    for (category, _) in report.defined.keys() {
        if conflicts::is_fios(category) && report.replace_path_mods(category).is_empty() {
            categories.entry(category.clone()).or_insert(());
        }
    }
    if categories.is_empty() {
        return Vec::new();
    }

    let mut vanilla_first: HashMap<String, HashMap<String, String>> = HashMap::new();
    for category in categories.keys() {
        let mut files = source::vanilla_files(game_dir, category);
        files.sort_by(|a, b| {
            let sa = conflicts::file_stem(&a.to_string_lossy()).to_owned();
            let sb = conflicts::file_stem(&b.to_string_lossy()).to_owned();
            sa.cmp(&sb)
        });
        let mut keys: HashMap<String, String> = HashMap::new();
        for full in files {
            let Ok(rel) = full.strip_prefix(game_dir) else { continue };
            let rel_str = crate::platform::game_path(rel);
            if report.shippers_for(&rel_str).is_some() {
                continue;
            }
            let Ok(bytes) = std::fs::read(&full) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            for key in source::index(category, text.trim_start_matches('\u{feff}')).into_keys() {
                keys.entry(key).or_insert_with(|| rel_str.clone());
            }
        }
        vanilla_first.insert(category.clone(), keys);
    }

    let mut found = Vec::new();
    for ((category, key), defs) in &report.defined {
        let Some(vanilla_keys) = vanilla_first.get(category) else { continue };
        let Some(vanilla_file) = vanilla_keys.get(key) else { continue };
        // If any enabled mod ships the exact same VFS path as vanilla, it
        // replaces vanilla's file at the VFS layer and wins.
        if report.shippers_for(vanilla_file).is_some() {
            continue;
        }
        let conflict = conflicts::ObjectConflict {
            category: category.clone(),
            key: key.clone(),
            definitions: defs.clone(),
        };
        let Some((win_idx, _)) = conflict.winner() else { continue };
        let winner = &defs[win_idx];
        if conflicts::file_stem(vanilla_file) < conflicts::file_stem(&winner.file) {
            let mod_id = ids.get(winner.mod_position).cloned().unwrap_or_default();
            let mod_name = names.get(winner.mod_position).cloned().unwrap_or_else(|| mod_id.clone());
            found.push(VanillaWinsFios {
                mod_position: winner.mod_position,
                mod_id,
                mod_name,
                category: category.clone(),
                key: key.clone(),
                mod_file: winner.file.clone(),
                vanilla_file: vanilla_file.clone(),
            });
        }
    }
    found.sort_by(|a, b| a.category.cmp(&b.category).then_with(|| a.key.cmp(&b.key)));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::conflicts::{self, ModInput};

    #[test]
    fn flags_mod_fios_object_sorting_after_vanilla_unless_vfs_shadowed() {
        let root = std::env::temp_dir().join(format!("drukhal-vanilla-fios-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = root.join("game");
        let mod_late = root.join("mod_late");
        let mod_shadow = root.join("mod_shadow");
        for (dir, rel, body) in [
            (&game, "events/00_base.txt", "namespace = v\ncountry_event = { id = v.1 }\n"),
            (&game, "events/00_other.txt", "namespace = v\ncountry_event = { id = v.2 }\n"),
            (&mod_late, "events/zz_late.txt", "namespace = v\ncountry_event = { id = v.1 }\n"),
            (&mod_shadow, "events/00_other.txt", "namespace = v\ncountry_event = { id = v.2 }\n"),
        ] {
            let full = dir.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, body).unwrap();
        }
        let inputs = vec![
            ModInput {
                root: Some(mod_late),
                replace_path: Vec::new(),
            },
            ModInput {
                root: Some(mod_shadow),
                replace_path: Vec::new(),
            },
        ];
        let report = conflicts::analyze(&inputs, None);
        let ids = vec!["mod/late.mod".into(), "mod/shadow.mod".into()];
        let names = vec!["Late".into(), "Shadow".into()];
        let found = find(&report, &ids, &names, &game);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].key, "v.1");
        assert_eq!(found[0].mod_name, "Late");
        assert_eq!(found[0].vanilla_file, "events/00_base.txt");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
