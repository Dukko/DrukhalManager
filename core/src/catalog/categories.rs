//! Curated Game Encyclopedia categories and generic `common/*` folder mapping.
//!
//! Adapted from Codex: Stellaris `catalog/categories.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

/// A curated top-level category in the Encyclopedia sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategoryDef {
    pub id: &'static str,
    pub name: &'static str,
    pub folders: &'static [&'static str],
}

pub const CURATED_CATEGORIES: &[CategoryDef] = &[
    CategoryDef {
        id: "technology",
        name: "Technology",
        folders: &["common/technology"],
    },
    CategoryDef {
        id: "buildings",
        name: "Buildings",
        folders: &["common/buildings"],
    },
    CategoryDef {
        id: "traits",
        name: "Traits",
        folders: &["common/traits"],
    },
    CategoryDef {
        id: "civics",
        name: "Civics",
        folders: &["common/governments/civics"],
    },
    CategoryDef {
        id: "traditions",
        name: "Traditions",
        folders: &["common/traditions", "common/tradition_categories"],
    },
    CategoryDef {
        id: "ascension_perks",
        name: "Ascension Perks",
        folders: &["common/ascension_perks"],
    },
    CategoryDef {
        id: "component_templates",
        name: "Ship Components",
        folders: &["common/component_templates"],
    },
    CategoryDef {
        id: "edicts",
        name: "Edicts",
        folders: &["common/edicts"],
    },
    CategoryDef {
        id: "decisions",
        name: "Decisions",
        folders: &["common/decisions"],
    },
    CategoryDef {
        id: "events",
        name: "Events",
        folders: &["events"],
    },
    CategoryDef {
        id: "relics",
        name: "Relics",
        folders: &["common/relics"],
    },
    CategoryDef {
        id: "species_classes",
        name: "Species Classes",
        folders: &["common/species_classes"],
    },
];

/// Maps a relative Stellaris folder (`common/buildings`, `events`, ...) to its
/// curated category id, or returns `folder` itself as a generic category.
pub fn category_id_for_folder(folder: &str) -> String {
    let norm = folder.replace('\\', "/").trim_matches('/').to_ascii_lowercase();
    for cat in CURATED_CATEGORIES {
        if cat.folders.iter().any(|f| *f == norm) {
            return cat.id.to_owned();
        }
    }
    norm
}

/// Returns the display name for a curated category id, or the folder name itself.
pub fn category_name(id: &str) -> &str {
    CURATED_CATEGORIES.iter().find(|c| c.id == id).map_or(id, |c| c.name)
}
