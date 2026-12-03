//! Reading every version of one conflicting object, and checking a merged
//! version before it goes into the patch. Used by the Conflicts page and the
//! folder and fix dialogs.

use std::path::PathBuf;

use crate::merge::file_merge::{self, Plan, Version};
use crate::merge::patch::{Print, VANILLA};
use crate::merge::source::{self, Source};
use crate::merge::validate::validate_object_since;

pub struct Loaded {
    pub vanilla: Option<Source>,
    pub sources: Vec<Source>,
    pub missing: Vec<String>,
    /// Fingerprints of the versions found, to notice later changes.
    pub prints: Vec<Print>,
}

impl Loaded {
    /// Whether there is anything to merge: two mods, or a mod and the game.
    pub fn mergeable(&self) -> bool {
        self.sources.len() >= 2 || (self.vanilla.is_some() && !self.sources.is_empty())
    }
}

pub fn load(category: &str, key: &str, game_dir: Option<&std::path::Path>, origins: Vec<(String, String, PathBuf, String)>) -> Loaded {
    load_with(category, key, game_dir.and_then(|dir| source::vanilla(dir, category, key)), origins)
}

/// Reads each mod's version of the object, given the game's version.
/// `origins` are (mod id, name, folder, file), in load order.
pub fn load_with(category: &str, key: &str, vanilla: Option<Source>, origins: Vec<(String, String, PathBuf, String)>) -> Loaded {
    let mut prints: Vec<Print> = vanilla.iter().map(|v| Print::new(VANILLA, "Vanilla", &v.file, &v.text)).collect();
    let mut sources = Vec::new();
    let mut missing = Vec::new();
    for (mod_id, label, root, file) in origins {
        let text = std::fs::read(root.join(&file))
            .ok()
            .and_then(|bytes| source::extract(category, key, &String::from_utf8_lossy(&bytes)));
        match text {
            Some(text) => {
                prints.push(Print::new(&mod_id, &label, &file, &text));
                sources.push(Source { label, file, text });
            }
            None => missing.push(label),
        }
    }
    Loaded {
        vanilla,
        sources,
        missing,
        prints,
    }
}

/// Reads each mod's copy of the file at `path` from `origins` (mod id, name,
/// folder; in load order) and the base game's, and plans merging them object
/// by object. Also returns fingerprints of the copies read.
pub fn load_objects(path: &str, origins: &[(String, String, PathBuf)], game_dir: Option<&std::path::Path>) -> Result<(Plan, Vec<Print>), String> {
    let (versions, vanilla, prints) = read_versions(path, origins, game_dir)?;
    file_merge::plan(path, vanilla.as_deref(), &versions).map(|plan| (plan, prints))
}

/// A file that doesn't split into objects, merged as one text.
#[derive(Debug, Clone)]
pub struct WholeFile {
    pub path: String,
    pub vanilla: Option<Source>,
    /// Each mod's copy, in load order.
    pub sources: Vec<Source>,
}

/// How a file's copies are combined: object by object when it splits into
/// objects, as a whole otherwise.
#[derive(Debug, Clone)]
pub enum FileLoad {
    Objects(Plan, Vec<Print>),
    Whole(WholeFile, Vec<Print>),
}

/// Reads every copy of the file at `path` from `origins` and the base game's,
/// and plans an object-by-object merge when the file splits into objects.
pub fn load_file(path: &str, origins: &[(String, String, PathBuf)], game_dir: Option<&std::path::Path>) -> Result<FileLoad, String> {
    let (versions, vanilla, prints) = read_versions(path, origins, game_dir)?;
    if file_merge::can_split(path)
        && let Ok(plan) = file_merge::plan(path, vanilla.as_deref(), &versions)
    {
        return Ok(FileLoad::Objects(plan, prints));
    }
    let source = |label: &str, text: &str| Source {
        label: label.to_owned(),
        file: path.to_owned(),
        text: text.to_owned(),
    };
    let whole = WholeFile {
        path: path.to_owned(),
        vanilla: vanilla.as_deref().map(|text| source("Vanilla", text)),
        sources: versions.iter().map(|v| source(&v.label, &v.text)).collect(),
    };
    Ok(FileLoad::Whole(whole, prints))
}

/// Each mod's copy of the file at `path` (in load order), the base game's,
/// and fingerprints of everything read.
#[allow(clippy::type_complexity)]
fn read_versions(
    path: &str,
    origins: &[(String, String, PathBuf)],
    game_dir: Option<&std::path::Path>,
) -> Result<(Vec<Version>, Option<String>, Vec<Print>), String> {
    let versions: Vec<Version> = origins
        .iter()
        .map(|(_, label, root)| {
            let bytes =
                std::fs::read(root.join(path)).map_err(|e| tf!("Could not read {label}'s copy: {error}", label = label.as_str(), error = e.to_string()))?;
            Ok(Version {
                label: label.clone(),
                text: String::from_utf8_lossy(&bytes).into_owned(),
            })
        })
        .collect::<Result<_, String>>()?;
    let vanilla = game_dir
        .and_then(|dir| std::fs::read(dir.join(path)).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let mut prints: Vec<Print> = vanilla.iter().map(|v| Print::new(VANILLA, "Vanilla", path, v)).collect();
    prints.extend(origins.iter().zip(&versions).map(|((id, label, _), v)| Print::new(id, label, path, &v.text)));
    Ok((versions, vanilla, prints))
}

/// Checks the edited script before it goes into the patch: it must pass the
/// checks an AI merge gets, and still define the object being merged. It need
/// not keep what each mod added; that is the user's call. Returns the text to
/// save; for localisation, comments and blank lines are dropped.
pub fn validate(category: &str, key: &str, text: &str) -> Result<String, String> {
    let validation = validate_object_since(category, key, text, None, &[], &[], None);
    match validation.error_summary() {
        Some(problems) => Err(problems),
        None => Ok(validation.normalized),
    }
}

/// Like [`validate`], also failing loudly if any covenant, patron, or
/// event-chain reference in `text` is missing from `vanilla` + `sources`.
pub fn validate_with_sources(category: &str, key: &str, text: &str, vanilla: Option<&Source>, sources: &[Source]) -> Result<String, String> {
    let normalized = validate(category, key, text)?;
    crate::merge::validate::check_dangling_references_text(&normalized, vanilla, sources)?;
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_copies(name: &str, path: &str, a: &str, b: &str) -> (PathBuf, Vec<(String, String, PathBuf)>) {
        let root = std::env::temp_dir().join(format!("drukhal-load-file-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut origins = Vec::new();
        for (label, text) in [("Mod A", a), ("Mod B", b)] {
            let folder = root.join(label);
            std::fs::create_dir_all(folder.join(path).parent().unwrap()).unwrap();
            std::fs::write(folder.join(path), text).unwrap();
            origins.push((format!("id_{label}"), label.to_owned(), folder));
        }
        (root, origins)
    }

    #[test]
    fn an_inline_script_is_merged_as_a_whole_file() {
        let path = "common/inline_scripts/districts/test.txt";
        let (root, origins) = two_copies("whole", path, "triggered_name = { text = a }\n", "triggered_name = { text = b }\n");

        let loaded = load_file(path, &origins, None).unwrap();

        let FileLoad::Whole(whole, prints) = loaded else {
            panic!("an inline script doesn't split into objects")
        };
        assert_eq!(
            whole.sources.iter().map(|s| (s.label.as_str(), s.text.as_str())).collect::<Vec<_>>(),
            [("Mod A", "triggered_name = { text = a }\n"), ("Mod B", "triggered_name = { text = b }\n")]
        );
        assert!(whole.vanilla.is_none());
        assert_eq!(prints.len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_building_file_is_planned_object_by_object() {
        let path = "common/buildings/00_test.txt";
        let (root, origins) = two_copies("objects", path, "lab = { cost = 1 }\n", "lab = { cost = 2 }\nfarm = { cost = 3 }\n");

        let loaded = load_file(path, &origins, None).unwrap();

        let FileLoad::Objects(plan, _) = loaded else {
            panic!("a buildings file splits into objects")
        };
        assert_eq!(plan.items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(), ["lab", "farm"]);
        assert_eq!(plan.conflicts().count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_copy_is_reported_by_mod() {
        let path = "common/buildings/00_test.txt";
        let (root, mut origins) = two_copies("missing", path, "a = { }\n", "b = { }\n");
        origins[1].2 = root.join("nowhere");

        let error = load_file(path, &origins, None).unwrap_err();

        assert!(error.contains("Mod B"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manual_save_rejects_duplicate_single_valued_key() {
        let err = validate("common/buildings", "building_lab", "building_lab = { cost = { a = 1 } cost = { a = 2 } }").unwrap_err();
        assert!(err.contains("`cost`"), "{err}");
    }

    #[test]
    fn manual_save_may_drop_a_mods_addition() {
        assert!(validate("common/buildings", "building_lab", "building_lab = { cost = { a = 1 } }").is_ok());
    }

    #[test]
    fn validates_merged_scripts() {
        assert!(validate("common/buildings", "building_lab", "@c = 1\nbuilding_lab = { cost = @c }").is_ok());
        assert!(
            validate("common/buildings", "building_lab", "building_lab = {")
                .unwrap_err()
                .contains("syntax error")
        );
        assert!(
            validate("common/buildings", "building_lab", "building_other = {}")
                .unwrap_err()
                .contains("must define")
        );
        assert!(
            validate("common/buildings", "building_lab", "building_lab = {}\nbuilding_extra = {}")
                .unwrap_err()
                .contains("nothing else")
        );
        assert!(validate("events", "ns.1", "country_event = { id = ns.1 }\ncountry_event = { id = ns.2 }").is_err());
        assert!(validate("events", "ns.1", "country_event = { id = ns.1 }").is_ok());
        assert_eq!(
            validate("localisation", "l_english:lab", "# merged: kept B\n lab:0 \"Lab\" \n").unwrap(),
            "lab:0 \"Lab\""
        );
        assert!(validate("localisation", "l_english:lab", "lab:0 \"A\"\nlab:0 \"B\"").is_err());
        assert!(validate("localisation", "l_english:lab", "other:0 \"x\"").is_err());

        // Scripted effects definitions can contain control blocks like `if` and `switch`
        let scripted_def = "mzilli_star_crisis_heat_planets = { if = { limit = { is_terraforming = yes } cancel_terraformation = yes } }";
        assert!(validate("common/scripted_effects", "mzilli_star_crisis_heat_planets", scripted_def).is_ok());

        // A scripted variable is its own object, and may bring other
        // `@variable` lines it needs.
        assert!(validate("common/scripted_variables", "@my_cost", "@my_cost = 100").is_ok());
        assert!(validate("common/scripted_variables", "@my_cost", "@helper = 2\n@my_cost = 100").is_ok());
        assert!(validate("common/scripted_variables", "@my_cost", "@other = 100").is_err());

        // A define is one key inside its block; the merged copy may bring the
        // `@variable` lines it needs.
        assert!(
            validate(
                "common/defines",
                "NGameplay.POLICY_YEARS",
                "@policy = 10\nNGameplay = {\n\tPOLICY_YEARS = @policy\n}"
            )
            .is_ok()
        );
        assert!(validate("common/defines", "NGameplay.POLICY_YEARS", "NGameplay = {\n\tPOLICY_YEARS = 10\n\tOTHER = 1\n}").is_ok());
        assert!(validate("common/defines", "NGameplay.POLICY_YEARS", "NGameplay = {\n\tOTHER = 1\n}").is_err());
    }

    #[test]
    fn manual_save_allows_conditional_and_identical_repeats() {
        let guarded_costs = "building_gaia = { resources = { category = planet_buildings cost = { trigger = { has_trait = a } energy = 1 } cost = { trigger = { has_trait = b } energy = 2 } cost = { energy = 5 } } }";
        assert!(validate("common/buildings", "building_gaia", guarded_costs).is_ok());
        let guarded_pictures =
            "country_event = { id = ns.1 picture = { trigger = { a = b } picture = GFX_a } picture = { trigger = { c = d } picture = GFX_b } picture = GFX_c }";
        assert!(validate("events", "ns.1", guarded_pictures).is_ok());
        assert!(validate("common/technology", "tech_a", "tech_a = { start_tech = yes start_tech = yes }").is_ok());
        assert!(validate("common/buildings", "building_lab", "building_lab = { cost = { a = 1 } cost = { a = 1 } }").is_ok());
    }

    #[test]
    fn manual_save_compares_repeats_under_the_same_guard() {
        let same_guard_other_body = "building_lab = { cost = { trigger = { a = b } energy = 1 } cost = { trigger = { a = b } energy = 2 } }";
        assert!(validate("common/buildings", "building_lab", same_guard_other_body).is_err());
        let same_guard_same_body = "building_lab = { cost = { trigger = { a = b } energy = 1 } cost = { trigger = { a = b } energy = 1 } }";
        assert!(validate("common/buildings", "building_lab", same_guard_same_body).is_ok());
    }

    #[test]
    fn manual_save_rejects_unguarded_conflicting_repeats() {
        assert!(validate("common/technology", "tech_a", "tech_a = { cost = 100 cost = 200 }").is_err());
        assert!(validate("common/buildings", "building_lab", "building_lab = { cost = { a = 1 } cost = { a = 2 } }").is_err());
    }

    fn script_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        let Ok(read) = std::fs::read_dir(dir) else { return };
        let mut paths: Vec<_> = read.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                script_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "txt") {
                out.push(path);
            }
        }
    }

    /// Runs both save validators over the base game's own scripts, which are
    /// valid, and prints what they reject.
    /// `DRUKHAL_STELLARIS_GAME=<game folder> cargo test save_validation_survey -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn save_validation_survey() {
        let Some(game) = std::env::var_os("DRUKHAL_STELLARIS_GAME").map(PathBuf::from) else {
            println!("SURVEY skipped: set DRUKHAL_STELLARIS_GAME");
            return;
        };
        let mut files = Vec::new();
        script_files(&game.join("common"), &mut files);
        script_files(&game.join("events"), &mut files);
        let (mut objects, mut object_rejects, mut file_rejects) = (0, 0, 0);
        for path in &files {
            let relative = path.strip_prefix(&game).unwrap().to_string_lossy().replace('\\', "/");
            if relative == "common/HOW_TO_MAKE_NEW_SHIPS.txt" {
                continue;
            }
            let text = String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned();
            let category = crate::merge::file_merge::category(&relative);
            if let Err(e) = crate::merge::file_merge::validate(&category, &text) {
                file_rejects += 1;
                println!("FILE {relative}: {e}");
            }
            for (key, object) in source::index(&category, &text) {
                objects += 1;
                if let Err(e) = validate(&category, &key, &object) {
                    object_rejects += 1;
                    println!("OBJECT {relative} {key}: {e}");
                }
            }
        }
        println!(
            "SURVEY {} files ({file_rejects} rejected), {objects} objects ({object_rejects} rejected)",
            files.len()
        );
    }
}
