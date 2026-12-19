//! Core headless operations shared by the CLI and stdio MCP server.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use drukhal_core::load_order_state::State;
use drukhal_core::merge::{conflicts, patch, scan, validate};
use drukhal_core::mods::collections::{self, Collection, Collections};
use drukhal_core::mods::{self, archive, load_order};
use drukhal_core::paradox::{game, launcher_db, steam};
use drukhal_core::platform;
use drukhal_core::settings::{self, Settings};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::backup;
use crate::crash::{self, CrashReport};

/// Read-only snapshot of discovered game, mods, settings, and collections.
pub struct HeadlessEnv {
    pub user_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub collections_path: PathBuf,
    pub settings: Settings,
    pub game: Option<game::GameInstall>,
    pub collections: Collections,
    pub state: State,
}

impl HeadlessEnv {
    pub fn load() -> Result<Self, String> {
        let home = platform::home_dir();
        let settings = Settings::load(&settings::path());
        let options = &settings.game;
        let libraries = steam::library_folders(&home);
        let workshop_dirs = steam::workshop_dirs(&home, steam::STELLARIS_APP_ID);
        let game = match &options.executable {
            Some(exe) => game::from_executable(exe).ok(),
            None => game::find(&libraries),
        };
        let user_dir = resolve_user_dir(options.data_dir.as_deref(), &libraries, game.as_ref());
        let found = mods::discover(&user_dir, &workshop_dirs).map_err(|e| format!("Failed to discover mods: {e}"))?;
        let state = State::new(found);
        let collections_path = collections::path();
        let collections = load_collections_safe(&collections_path, state.enabled_ids())?;

        Ok(Self {
            user_dir,
            backup_dir: platform::data_dir().join("backups"),
            collections_path,
            settings,
            game,
            collections,
            state,
        })
    }

    pub fn game_dir(&self) -> Option<PathBuf> {
        self.game.as_ref().map(|g| g.dir.clone())
    }

    pub fn game_version(&self) -> Option<&str> {
        self.game.as_ref().and_then(|g| g.version.as_deref())
    }

    pub fn resolve_collection(&self, name: Option<&str>) -> Result<&Collection, String> {
        let target_name = name.unwrap_or(&self.collections.active);
        self.collections.get(target_name).ok_or_else(|| format!("Collection `{target_name}` not found"))
    }

    /// Resolves the patch target for `collection` without mutating `collections.json`.
    pub fn patch_target_for(&self, collection: &Collection) -> patch::Target {
        if let Some(folder) = &collection.patch {
            patch::Target::new(folder, &collection.name).in_dir(collection.patch_dir.clone())
        } else {
            let legacy = patch::Target::new(patch::LEGACY_FOLDER, &collection.name);
            if legacy.root(&self.user_dir).is_dir() {
                legacy
            } else {
                let folder = patch::folder_for(&collection.name, |f| patch::Target::new(f, "").root(&self.user_dir).is_dir());
                patch::Target::new(&folder, &collection.name).in_dir(collection.patch_dir.clone())
            }
        }
    }

    /// Maps enabled mod ids (and `VANILLA`) to their unpacked roots on disk.
    pub fn stale_roots(&self) -> HashMap<String, PathBuf> {
        let mut roots: HashMap<String, PathBuf> = self
            .state
            .enabled
            .iter()
            .filter_map(|&i| Some((self.state.mods[i].id.clone(), archive::cached(self.state.mods[i].content.as_deref()?)?)))
            .collect();
        if let Some(dir) = self.game_dir() {
            roots.insert(patch::VANILLA.to_owned(), dir);
        }
        roots
    }
}

fn resolve_user_dir(data_dir: Option<&Path>, libraries: &[PathBuf], game: Option<&game::GameInstall>) -> PathBuf {
    data_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| steam::resolve_stellaris_user_dir(libraries, game.map(|g| (g.dir.as_path(), g.is_windows_build()))))
}

fn unique_corrupt_backup_path(path: &Path) -> PathBuf {
    let stamp = backup::utc_timestamp_compact();
    let base = path.with_extension(format!("json.corrupt-{stamp}"));
    if !base.exists() {
        return base;
    }
    (1..)
        .map(|i| path.with_extension(format!("json.corrupt-{stamp}-{i}")))
        .find(|cand| !cand.exists())
        .unwrap()
}

fn load_collections_safe(path: &Path, enabled_ids: Vec<String>) -> Result<Collections, String> {
    match Collections::load(path) {
        Ok(Some(c)) => Ok(c),
        Ok(None) => Ok(Collections::starting_with(enabled_ids)),
        Err(e) => {
            if path.exists() {
                let backup_path = unique_corrupt_backup_path(path);
                match platform::rename(path, &backup_path) {
                    Ok(()) => Err(format!(
                        "Failed to load collections from {}: {e}; backed up corrupt file to {}",
                        path.display(),
                        backup_path.display()
                    )),
                    Err(re) => Err(format!(
                        "Failed to load collections from {}: {e}; also failed to back up corrupt file to {}: {re}",
                        path.display(),
                        backup_path.display()
                    )),
                }
            } else {
                Err(format!("Failed to load collections from {}: {e}", path.display()))
            }
        }
    }
}

fn is_pinned_last_on_disk(state: &State) -> bool {
    !state.dirty && state.enabled.last().is_some_and(|&i| patch::is_patch(&state.mods[i].id))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResult {
    pub active_collection: String,
    pub inspected_collection: String,
    pub patch_folder: String,
    pub patch_root: PathBuf,
    pub patch_exists: bool,
    pub patch_enabled: bool,
    pub pinned_last: bool,
    pub total_mods: usize,
    pub enabled_mods: usize,
    pub enabled_non_patch_mods: usize,
    pub disabled_mods: usize,
    pub game_version: Option<String>,
    pub user_dir: PathBuf,
    pub game_dir: Option<PathBuf>,
}

pub fn status(collection: Option<&str>) -> Result<StatusResult, String> {
    let env = HeadlessEnv::load()?;
    let col = env.resolve_collection(collection)?;
    let target = env.patch_target_for(col);
    let patch_root = target.root(&env.user_dir);
    let patch_enabled = env.state.enabled.iter().any(|&i| patch::is_patch(&env.state.mods[i].id));
    let pinned_last = is_pinned_last_on_disk(&env.state);
    let enabled_non_patch_mods = env.state.enabled.iter().filter(|&&i| !patch::is_patch(&env.state.mods[i].id)).count();

    Ok(StatusResult {
        active_collection: env.collections.active.clone(),
        inspected_collection: col.name.clone(),
        patch_folder: target.folder.clone(),
        patch_root: patch_root.clone(),
        patch_exists: patch_root.is_dir(),
        patch_enabled,
        pinned_last,
        total_mods: env.state.mods.len(),
        enabled_mods: env.state.enabled.len(),
        enabled_non_patch_mods,
        disabled_mods: env.state.disabled().len(),
        game_version: env.game_version().map(str::to_owned),
        user_dir: env.user_dir,
        game_dir: env.game.map(|g| g.dir),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanResult {
    pub file_conflict_count: usize,
    pub object_conflict_count: usize,
    pub simple_object_count: usize,
    pub error_count: usize,
    pub skipped_mods_count: usize,
    pub seconds: f32,
    pub file_conflicts: Vec<ScanFileConflict>,
    pub object_conflicts: Vec<ScanObjectConflict>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanFileConflict {
    pub path: String,
    pub mod_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanObjectConflict {
    pub category: String,
    pub key: String,
    pub mod_names: Vec<String>,
    pub simple_reason: Option<String>,
}

pub fn run_scan() -> Result<ScanResult, String> {
    let env = HeadlessEnv::load()?;
    let languages = env.settings.game.languages(&env.user_dir);
    let game_dir = env.game_dir();
    let version = env.game_version().map(str::to_owned);
    let analysis = scan::run(
        &env.state.mods,
        &env.state.enabled,
        env.state.revision,
        &languages,
        game_dir.as_deref(),
        version.as_deref(),
    );

    let file_conflicts = analysis
        .report
        .files
        .iter()
        .map(|f| ScanFileConflict {
            path: f.path.clone(),
            mod_names: f.mods.iter().map(|&p| analysis.name(p).to_owned()).collect(),
        })
        .collect();

    let object_conflicts = analysis
        .report
        .objects
        .iter()
        .enumerate()
        .map(|(idx, o)| ScanObjectConflict {
            category: o.category.clone(),
            key: o.key.clone(),
            mod_names: o.definitions.iter().map(|d| analysis.name(d.mod_position).to_owned()).collect(),
            simple_reason: analysis.simple.get(&idx).cloned(),
        })
        .collect();

    Ok(ScanResult {
        file_conflict_count: analysis.report.files.len(),
        object_conflict_count: analysis.report.objects.len(),
        simple_object_count: analysis.simple.len(),
        error_count: analysis.report.errors.len(),
        skipped_mods_count: analysis.report.skipped.len(),
        seconds: analysis.seconds,
        file_conflicts,
        object_conflicts,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriftedMerge {
    pub kind: String,
    pub patch_file: String,
    pub category: Option<String>,
    pub key: Option<String>,
    pub mod_id: Option<String>,
    pub mod_name: Option<String>,
    pub source_file: Option<String>,
    pub expected_hash: Option<String>,
    pub actual_hash: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FreshnessResult {
    pub patch_root: PathBuf,
    pub merges_checked: usize,
    pub drifted_count: usize,
    pub is_fresh: bool,
    pub drifted: Vec<DriftedMerge>,
}

pub fn freshness(collection: Option<&str>) -> Result<FreshnessResult, String> {
    let env = HeadlessEnv::load()?;
    let col = env.resolve_collection(collection)?;
    let target = env.patch_target_for(col);
    let root = target.root(&env.user_dir);
    let roots = env.stale_roots();
    freshness_at(&root, &roots)
}

pub fn freshness_at(root: &Path, roots: &HashMap<String, PathBuf>) -> Result<FreshnessResult, String> {
    let (merges, files) = patch::read_manifest(root).map_err(|e| format!("Failed to read manifest in {}: {e}", root.display()))?;
    let mut drifted = Vec::new();

    for m in &merges {
        if m.prints.is_empty() {
            drifted.push(DriftedMerge {
                kind: "object".to_owned(),
                patch_file: m.file.clone(),
                category: Some(m.category.clone()),
                key: Some(m.key.clone()),
                mod_id: None,
                mod_name: None,
                source_file: None,
                expected_hash: None,
                actual_hash: None,
                reason: "untracked (no source prints)".to_owned(),
            });
            continue;
        }
        for p in &m.prints {
            let Some(mod_root) = roots.get(&p.mod_id) else {
                drifted.push(DriftedMerge {
                    kind: "object".to_owned(),
                    patch_file: m.file.clone(),
                    category: Some(m.category.clone()),
                    key: Some(m.key.clone()),
                    mod_id: Some(p.mod_id.clone()),
                    mod_name: Some(p.name.clone()),
                    source_file: Some(p.file.clone()),
                    expected_hash: Some(p.hash.clone()),
                    actual_hash: None,
                    reason: format!("source `{}` ({}) is not available", p.name, p.mod_id),
                });
                continue;
            };
            let actual = drukhal_core::merge::source::contained(mod_root, &p.file)
                .and_then(|path| std::fs::read_to_string(path).ok())
                .and_then(|t| drukhal_core::merge::source::extract(&m.category, &m.key, &t))
                .map(|text| patch::fingerprint(&text));
            match actual {
                None => drifted.push(DriftedMerge {
                    kind: "object".to_owned(),
                    patch_file: m.file.clone(),
                    category: Some(m.category.clone()),
                    key: Some(m.key.clone()),
                    mod_id: Some(p.mod_id.clone()),
                    mod_name: Some(p.name.clone()),
                    source_file: Some(p.file.clone()),
                    expected_hash: Some(p.hash.clone()),
                    actual_hash: None,
                    reason: format!("`{}` no longer defines {} in {}", p.name, m.key, p.file),
                }),
                Some(h) if h != p.hash => drifted.push(DriftedMerge {
                    kind: "object".to_owned(),
                    patch_file: m.file.clone(),
                    category: Some(m.category.clone()),
                    key: Some(m.key.clone()),
                    mod_id: Some(p.mod_id.clone()),
                    mod_name: Some(p.name.clone()),
                    source_file: Some(p.file.clone()),
                    expected_hash: Some(p.hash.clone()),
                    actual_hash: Some(h),
                    reason: format!("`{}` ({}) drifted since merge", p.name, p.file),
                }),
                Some(_) => {}
            }
        }
    }

    for f in &files {
        if f.prints.is_empty() {
            drifted.push(DriftedMerge {
                kind: "file".to_owned(),
                patch_file: f.path.clone(),
                category: None,
                key: None,
                mod_id: None,
                mod_name: None,
                source_file: None,
                expected_hash: None,
                actual_hash: None,
                reason: "untracked (no source prints)".to_owned(),
            });
            continue;
        }
        for p in &f.prints {
            let Some(mod_root) = roots.get(&p.mod_id) else {
                drifted.push(DriftedMerge {
                    kind: "file".to_owned(),
                    patch_file: f.path.clone(),
                    category: None,
                    key: None,
                    mod_id: Some(p.mod_id.clone()),
                    mod_name: Some(p.name.clone()),
                    source_file: Some(p.file.clone()),
                    expected_hash: Some(p.hash.clone()),
                    actual_hash: None,
                    reason: format!("source `{}` ({}) is not available", p.name, p.mod_id),
                });
                continue;
            };
            match drukhal_core::merge::source::contained(mod_root, &p.file).map(std::fs::read_to_string) {
                None | Some(Err(_)) => drifted.push(DriftedMerge {
                    kind: "file".to_owned(),
                    patch_file: f.path.clone(),
                    category: None,
                    key: None,
                    mod_id: Some(p.mod_id.clone()),
                    mod_name: Some(p.name.clone()),
                    source_file: Some(p.file.clone()),
                    expected_hash: Some(p.hash.clone()),
                    actual_hash: None,
                    reason: format!("`{}` no longer ships {}", p.name, p.file),
                }),
                Some(Ok(text)) => {
                    let actual = patch::fingerprint(&text);
                    if actual != p.hash {
                        drifted.push(DriftedMerge {
                            kind: "file".to_owned(),
                            patch_file: f.path.clone(),
                            category: None,
                            key: None,
                            mod_id: Some(p.mod_id.clone()),
                            mod_name: Some(p.name.clone()),
                            source_file: Some(p.file.clone()),
                            expected_hash: Some(p.hash.clone()),
                            actual_hash: Some(actual),
                            reason: format!("`{}` ({}) drifted since merge", p.name, p.file),
                        });
                    }
                }
            }
        }
    }

    let merges_checked = merges.len() + files.len();
    let drifted_count = drifted.len();
    Ok(FreshnessResult {
        patch_root: root.to_path_buf(),
        merges_checked,
        drifted_count,
        is_fresh: drifted_count == 0,
        drifted,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrossFileConflict {
    pub category: String,
    pub key: String,
    pub files: Vec<String>,
    pub fios: bool,
    pub sort_order_winner: String,
    pub full_copy_vs_targeted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidateResult {
    pub patch_root: PathBuf,
    pub files_checked: usize,
    pub merges_checked: usize,
    pub ok: bool,
    pub brace_errors: Vec<String>,
    pub cross_file_duplicates: Vec<String>,
    pub cross_file_conflicts: Vec<CrossFileConflict>,
    #[serde(default)]
    pub misplaced_prefixes: Vec<String>,
    pub intra_file_duplicates: Vec<String>,
    pub redundant_merges: Vec<String>,
    pub stale_prints: Vec<String>,
}

pub fn validate_patch(patch_dir: Option<&Path>, check_freshness: bool) -> Result<ValidateResult, String> {
    let (root, roots) = if let Some(dir) = patch_dir {
        let roots = if check_freshness {
            HeadlessEnv::load().ok().map(|e| e.stale_roots())
        } else {
            None
        };
        (dir.to_path_buf(), roots)
    } else {
        let env = HeadlessEnv::load()?;
        let col = env.resolve_collection(None)?;
        let root = env.patch_target_for(col).root(&env.user_dir);
        let roots = check_freshness.then(|| env.stale_roots());
        (root, roots)
    };

    validate_patch_at(&root, roots.as_ref())
}

pub fn validate_patch_at(root: &Path, roots: Option<&HashMap<String, PathBuf>>) -> Result<ValidateResult, String> {
    let report = patch::validate_dir(root, roots).map_err(|e| format!("Failed to validate {}: {e}", root.display()))?;
    let cross_file_conflicts = cross_file_conflicts_from_report(&report.findings);

    Ok(ValidateResult {
        patch_root: root.to_path_buf(),
        files_checked: report.files_checked,
        merges_checked: report.merges_checked,
        ok: report.is_ok(),
        brace_errors: report.brace_errors,
        cross_file_duplicates: report.cross_file_duplicates,
        cross_file_conflicts,
        misplaced_prefixes: report.misplaced_prefixes,
        intra_file_duplicates: report.intra_file_duplicates,
        redundant_merges: report.redundant_merges,
        stale_prints: report.stale_prints,
    })
}

fn cross_file_conflicts_from_report(findings: &[patch::PatchFinding]) -> Vec<CrossFileConflict> {
    let mut out = Vec::new();
    for f in findings {
        if f.kind != patch::FindingKind::CrossFileDuplicate {
            continue;
        }
        let Some((category, key)) = &f.object else {
            continue;
        };
        let mut files = f.related_files.clone();
        files.sort_by(|a, b| conflicts::file_stem(a).cmp(conflicts::file_stem(b)).then_with(|| a.cmp(b)));
        let fios = conflicts::is_fios(category);
        let sort_order_winner = if fios {
            files.first().cloned().unwrap_or_default()
        } else {
            files.last().cloned().unwrap_or_default()
        };
        let has_targeted = files.iter().any(|f| is_targeted_patch_file(f));
        let has_full_copy = files.iter().any(|f| !is_targeted_patch_file(f));
        out.push(CrossFileConflict {
            category: category.clone(),
            key: key.clone(),
            files,
            fios,
            sort_order_winner,
            full_copy_vs_targeted: has_targeted && has_full_copy,
        });
    }
    out
}

fn is_targeted_patch_file(rel: &str) -> bool {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    base.starts_with("伞") || base.starts_with("!!!!!!")
}

pub fn crash_parse(crash_dir: &Path) -> Result<CrashReport, String> {
    let user_dir = HeadlessEnv::load().ok().map(|e| e.user_dir);
    crash::parse_crash_dir(crash_dir, user_dir.as_deref()).map_err(|e| format!("Failed to parse crash dir: {e}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebuildResult {
    pub collection: String,
    pub patch_root: PathBuf,
    pub dry_run: bool,
    pub backup_path: Option<PathBuf>,
    pub planned_writes: Vec<String>,
    pub picks_updated: usize,
    pub merges_regenerated: usize,
    pub pinned_last: bool,
    pub load_order_saved: bool,
    pub validation: ValidateResult,
}

pub fn rebuild(collection: Option<&str>, backup_dir: Option<&Path>, dry_run: bool) -> Result<RebuildResult, String> {
    let mut env = HeadlessEnv::load()?;
    let col = env.resolve_collection(collection)?.clone();
    let target = env.patch_target_for(&col);
    let patch_root = target.root(&env.user_dir);
    let _lock = backup::maybe_acquire_collection_lock(&target.folder, !dry_run).map_err(|e| format!("{e}"))?;

    let backup_dir = backup_dir.map(Path::to_path_buf).unwrap_or_else(backup::default_backup_dir);
    let roots = env.stale_roots();
    let game_version = env.game_version().map(str::to_owned);

    let (merges, _) = patch::read_manifest(&patch_root).map_err(|e| format!("Failed to read manifest: {e}"))?;

    let mut planned_writes = Vec::new();
    let planned_backup = backup::planned_backup_path(&backup_dir, &target.folder);
    if patch_root.is_dir() {
        planned_writes.push(format!("backup: {}", planned_backup.display()));
    }
    for m in &merges {
        planned_writes.push(format!("write: {}", patch_root.join(&m.file).display()));
    }
    planned_writes.push(format!("link: {}", patch_root.join("descriptor.mod").display()));

    if dry_run {
        let needs_pin_save = env.state.dirty;
        if needs_pin_save {
            planned_writes.push("load_order: re-pin patch last and save dlc_load.json / collections.json".to_owned());
        }
        let validation = validate_patch_at(&patch_root, Some(&roots))?;
        return Ok(RebuildResult {
            collection: col.name,
            patch_root,
            dry_run: true,
            backup_path: Some(planned_backup),
            planned_writes,
            picks_updated: 0,
            merges_regenerated: merges.len(),
            pinned_last: is_pinned_last_on_disk(&env.state),
            load_order_saved: false,
            validation,
        });
    }

    // 1. Backup current patch folder before mutating.
    let backup_path = backup::backup_patch_tarball(&patch_root, &target.folder, &backup_dir).map_err(|e| format!("Failed to create backup tarball: {e}"))?;

    // 2. Open patch, pre-validate picks and non-pick merges, update single-source picks if any, then atomically regenerate all merges.
    let mut opened = patch::Patch::open(&env.user_dir, &target).map_err(|e| format!("Failed to open patch: {e}"))?;
    let picks = opened.picks_to_update(&roots);
    let picks_updated = picks.len();
    for pick in &picks {
        if let Some((category, _)) = &pick.object {
            let text = String::from_utf8_lossy(&pick.contents);
            ensure_valid_script(&pick.path, category, &text)?;
        }
    }
    for m in opened.merges() {
        let replaced_by_pick = picks
            .iter()
            .any(|p| p.object.as_ref().is_some_and(|(cat, key)| cat == &m.category && key == &m.key));
        if !replaced_by_pick {
            let _ = validate_rel_path(&m.file)?;
            let rendered = patch::render_merge(&m.category, &m.key, &m.script);
            ensure_valid_script(&m.file, &m.category, &rendered)?;
        }
    }
    if !picks.is_empty() {
        opened
            .update_picks(&env.user_dir, game_version.as_deref(), picks)
            .map_err(|e| format!("Failed to update picks: {e}"))?;
    }

    let merges_regenerated = regenerate_merges_atomic(&patch_root, opened.merges())?;

    patch::link(&env.user_dir, &target).map_err(|e| format!("Failed to link patch descriptors: {e}"))?;

    // 3. Save load order if `State::new` fixed patch pinning.
    let mut load_order_saved = false;
    if env.state.dirty {
        let ids = env.state.enabled_ids();
        load_order::save(&env.user_dir, &env.backup_dir, &ids).map_err(|e| format!("Failed to save load order: {e}"))?;
        let active = env.collections.active.clone();
        if let Some(c) = env.collections.get_mut(&active) {
            c.update(ids, &env.state.mods);
        }
        env.collections
            .save(&env.collections_path)
            .map_err(|e| format!("Failed to save collections: {e}"))?;
        let playset: Vec<launcher_db::PlaysetMod> = env
            .state
            .enabled
            .iter()
            .map(|&i| {
                let m = &env.state.mods[i];
                launcher_db::PlaysetMod {
                    registry_id: m.id.clone(),
                    steam_id: m.descriptor.remote_file_id,
                    name: mods::display_name(m).to_owned(),
                    dir: m.content.clone(),
                    is_archive: m.descriptor.is_archive,
                    tags: m.descriptor.tags.clone(),
                    supported_version: m.descriptor.game_version().to_owned(),
                    steam: m.steam,
                }
            })
            .collect();
        let playset_name = collections::playset_name(&active);
        let _ = launcher_db::sync(&env.user_dir, &env.backup_dir, &playset_name, &playset);
        env.state.dirty = false;
        load_order_saved = true;
    }

    // 4. Validate the rebuilt patch.
    let validation = validate_patch_at(&patch_root, Some(&roots))?;
    let pinned_last = is_pinned_last_on_disk(&env.state);

    Ok(RebuildResult {
        collection: col.name,
        patch_root,
        dry_run: false,
        backup_path,
        planned_writes,
        picks_updated,
        merges_regenerated,
        pinned_last,
        load_order_saved,
        validation,
    })
}

fn ensure_valid_script(file_label: &str, category: &str, text: &str) -> Result<(), String> {
    let problems = validate::script_file_problems(category, text);
    let errors: Vec<String> = problems
        .into_iter()
        .filter(|p| matches!(p.kind, validate::ProblemKind::Syntax | validate::ProblemKind::ScriptedEffectBlock))
        .map(|p| format!("{file_label}: {}", p.message))
        .collect();
    if !errors.is_empty() {
        return Err(format!("Validation failed before write:\n{}", errors.join("\n")));
    }
    Ok(())
}

fn regenerate_merges_atomic(patch_root: &Path, merges: &[patch::Merge]) -> Result<usize, String> {
    let mut prepared: Vec<(PathBuf, Vec<u8>)> = Vec::with_capacity(merges.len());
    for m in merges {
        let rel = validate_rel_path(&m.file)?;
        let rendered = patch::render_merge(&m.category, &m.key, &m.script);
        ensure_valid_script(&m.file, &m.category, &rendered)?;
        prepared.push((patch_root.join(rel), rendered.into_bytes()));
    }
    write_batch_atomic(&prepared)?;
    Ok(prepared.len())
}

fn write_batch_atomic(files: &[(PathBuf, Vec<u8>)]) -> Result<(), String> {
    let mut staged: Vec<(PathBuf, &PathBuf)> = Vec::with_capacity(files.len());
    for (dest, contents) in files {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            for (tmp, _) in &staged {
                let _ = std::fs::remove_file(tmp);
            }
            return Err(format!("Failed to create dir for {}: {e}", dest.display()));
        }
        let tmp = backup::temp_sibling_path(dest);
        let stage_res = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(contents)?;
            file.sync_all()
        })();
        if let Err(e) = stage_res {
            let _ = std::fs::remove_file(&tmp);
            for (prev_tmp, _) in &staged {
                let _ = std::fs::remove_file(prev_tmp);
            }
            return Err(format!("Failed to stage {}: {e}", dest.display()));
        }
        staged.push((tmp, dest));
    }

    for (idx, (tmp, dest)) in staged.iter().enumerate() {
        if let Err(e) = platform::rename(tmp, dest) {
            for (rem_tmp, _) in &staged[idx..] {
                let _ = std::fs::remove_file(rem_tmp);
            }
            return Err(format!("Failed to write {}: {e}", dest.display()));
        }
    }
    Ok(())
}

fn write_file_synced(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::File::create(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StashManifest {
    pub set: String,
    pub collection: String,
    pub patch_root: PathBuf,
    pub created_at_utc: String,
    pub files: Vec<StashedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StashedFile {
    pub relative_path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StashResult {
    pub set: String,
    pub staging_dir: PathBuf,
    pub files: Vec<StashedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreResult {
    pub set: String,
    pub patch_root: PathBuf,
    pub restored_files: Vec<String>,
}

fn validate_set_name(set: &str) -> Result<(), String> {
    if set.is_empty() || set == "." || set == ".." || set.contains('/') || set.contains('\\') {
        return Err(format!("Invalid stash set name `{set}`"));
    }
    Ok(())
}

fn validate_rel_path(rel: &str) -> Result<PathBuf, String> {
    let p = Path::new(rel);
    if p.is_absolute() || rel.is_empty() {
        return Err(format!("Path `{rel}` must be relative to the patch folder"));
    }
    for comp in p.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(format!("Unsafe relative path `{rel}`"));
        }
    }
    Ok(p.to_path_buf())
}

fn stash_dir_for(collection_folder: &str, set: &str) -> PathBuf {
    platform::data_dir().join("stash").join(collection_folder).join(set)
}

pub fn stash_files(set: &str, files: &[String], collection: Option<&str>) -> Result<StashResult, String> {
    validate_set_name(set)?;
    if files.is_empty() {
        return Err("At least one file path is required for stash".to_owned());
    }
    let env = HeadlessEnv::load()?;
    let col = env.resolve_collection(collection)?;
    let target = env.patch_target_for(col);
    let patch_root = target.root(&env.user_dir);
    let _lock = backup::acquire_collection_lock(&target.folder).map_err(|e| format!("{e}"))?;

    let staging_dir = stash_dir_for(&target.folder, set);
    stash_files_at(&patch_root, &staging_dir, &col.name, set, files)
}

pub fn stash_files_at(patch_root: &Path, staging_dir: &Path, collection_name: &str, set: &str, files: &[String]) -> Result<StashResult, String> {
    if staging_dir.exists() {
        return Err(format!("Stash set `{set}` already exists at {}", staging_dir.display()));
    }

    let mut rel_paths = Vec::with_capacity(files.len());
    let mut seen = HashSet::new();
    for f in files {
        let rel = validate_rel_path(f)?;
        let rel_str = platform::game_path(&rel);
        if !seen.insert(rel_str.clone()) {
            continue;
        }
        let src = patch_root.join(&rel);
        if !src.is_file() {
            return Err(format!("Patch file not found: {}", src.display()));
        }
        rel_paths.push((rel_str, rel));
    }

    if let Some(parent) = staging_dir.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create stash root: {e}"))?;
    }

    let tmp_staging = backup::temp_sibling_path(staging_dir);
    let tmp_files_dir = tmp_staging.join("files");

    let stage_res: Result<(Vec<StashedFile>, Vec<Vec<u8>>), String> = (|| {
        std::fs::create_dir_all(&tmp_files_dir).map_err(|e| format!("Failed to create staging dir: {e}"))?;
        let mut stashed = Vec::with_capacity(rel_paths.len());
        let mut staged_bytes = Vec::with_capacity(rel_paths.len());
        for (rel_str, rel) in &rel_paths {
            let src = patch_root.join(rel);
            let bytes = std::fs::read(&src).map_err(|e| format!("Failed to read {}: {e}", src.display()))?;
            let sha256: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
            let dst = tmp_files_dir.join(rel);
            write_file_synced(&dst, &bytes).map_err(|e| format!("Failed to stage {} in stash: {e}", src.display()))?;
            stashed.push(StashedFile {
                relative_path: rel_str.clone(),
                sha256,
            });
            staged_bytes.push(bytes);
        }

        let manifest = StashManifest {
            set: set.to_owned(),
            collection: collection_name.to_owned(),
            patch_root: patch_root.to_path_buf(),
            created_at_utc: backup::utc_timestamp_compact(),
            files: stashed.clone(),
        };
        let json = serde_json::to_vec_pretty(&manifest).map_err(|e| format!("Failed to serialize stash manifest: {e}"))?;
        write_file_synced(&tmp_staging.join("manifest.json"), &json).map_err(|e| format!("Failed to write stash manifest: {e}"))?;
        Ok((stashed, staged_bytes))
    })();

    let (stashed, staged_bytes) = match stage_res {
        Ok(res) => res,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp_staging);
            return Err(e);
        }
    };

    if let Err(e) = platform::rename(&tmp_staging, staging_dir) {
        let _ = std::fs::remove_dir_all(&tmp_staging);
        return Err(format!("Failed to commit stash `{set}`: {e}"));
    }

    let mut removed: Vec<(&PathBuf, Vec<u8>)> = Vec::with_capacity(rel_paths.len());
    for (i, (_, rel)) in rel_paths.iter().enumerate() {
        let src = patch_root.join(rel);
        if let Err(e) = std::fs::remove_file(&src) {
            let mut rollback_ok = true;
            for (prev_rel, bytes) in &removed {
                if backup::write_atomic(&patch_root.join(prev_rel), bytes).is_err() {
                    rollback_ok = false;
                }
            }
            if rollback_ok {
                let _ = std::fs::remove_dir_all(staging_dir);
            }
            return Err(format!("Failed to remove {} after stashing: {e}", src.display()));
        }
        removed.push((rel, staged_bytes[i].clone()));
    }

    Ok(StashResult {
        set: set.to_owned(),
        staging_dir: staging_dir.to_path_buf(),
        files: stashed,
    })
}

pub fn restore_files(set: &str, collection: Option<&str>) -> Result<RestoreResult, String> {
    validate_set_name(set)?;
    let env = HeadlessEnv::load()?;
    let col = env.resolve_collection(collection)?;
    let target = env.patch_target_for(col);
    let _lock = backup::acquire_collection_lock(&target.folder).map_err(|e| format!("{e}"))?;

    let staging_dir = stash_dir_for(&target.folder, set);
    restore_files_at(&staging_dir, set)
}

pub fn restore_files_at(staging_dir: &Path, set: &str) -> Result<RestoreResult, String> {
    let manifest_path = staging_dir.join("manifest.json");
    let raw = std::fs::read_to_string(&manifest_path).map_err(|e| format!("Failed to read stash manifest {}: {e}", manifest_path.display()))?;
    let manifest: StashManifest = serde_json::from_str(&raw).map_err(|e| format!("Invalid stash manifest: {e}"))?;

    let mut prepared = Vec::with_capacity(manifest.files.len());
    let mut restored_files = Vec::with_capacity(manifest.files.len());
    for entry in &manifest.files {
        let rel = validate_rel_path(&entry.relative_path)?;
        let src = staging_dir.join("files").join(&rel);
        let bytes = std::fs::read(&src).map_err(|e| format!("Failed to read stashed {}: {e}", src.display()))?;
        let dst = manifest.patch_root.join(&rel);
        prepared.push((dst, bytes));
        restored_files.push(entry.relative_path.clone());
    }

    write_batch_atomic(&prepared)?;
    let _ = std::fs::remove_dir_all(staging_dir);
    Ok(RestoreResult {
        set: set.to_owned(),
        patch_root: manifest.patch_root,
        restored_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_reports_full_copy_vs_targeted_sort_order_winners() {
        let root = std::env::temp_dir().join(format!("dmctl-validate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("common/zones")).unwrap();
        std::fs::create_dir_all(root.join("events")).unwrap();

        // LIOS: common/zones -> 00_zones.txt vs 伞* (last wins -> 伞*)
        std::fs::write(root.join("common/zones/00_zones.txt"), "zone_x = { a = 1 }\n").unwrap();
        std::fs::write(root.join("common/zones/伞伞伞_drukhal_zone_x.txt"), "zone_x = { a = 2 }\n").unwrap();

        // FIOS: events -> 00_* vs !!!!!!_* (first wins -> !!!!!!_*)
        std::fs::write(root.join("events/00_events.txt"), "namespace = ev\ncountry_event = { id = ev.1 }\n").unwrap();
        std::fs::write(
            root.join("events/!!!!!!_drukhal_ev.1.txt"),
            "namespace = ev\ncountry_event = { id = ev.1 hide_window = yes }\n",
        )
        .unwrap();

        let res = validate_patch_at(&root, None).unwrap();
        assert!(!res.ok);
        assert_eq!(res.cross_file_conflicts.len(), 2);

        let event_conflict = res.cross_file_conflicts.iter().find(|c| c.key == "ev.1").unwrap();
        assert!(event_conflict.fios);
        assert!(event_conflict.full_copy_vs_targeted);
        assert_eq!(event_conflict.sort_order_winner, "events/!!!!!!_drukhal_ev.1.txt");

        let zone_conflict = res.cross_file_conflicts.iter().find(|c| c.key == "zone_x").unwrap();
        assert!(!zone_conflict.fios);
        assert!(zone_conflict.full_copy_vs_targeted);
        assert_eq!(zone_conflict.sort_order_winner, "common/zones/伞伞伞_drukhal_zone_x.txt");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_patch_ignores_non_object_and_append_duplicates() {
        let root = std::env::temp_dir().join(format!("dmctl-validate-non-object-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("common/on_actions")).unwrap();
        std::fs::create_dir_all(root.join("gfx/portraits/portraits")).unwrap();
        std::fs::create_dir_all(root.join("gfx/portraits/asset_selectors")).unwrap();

        std::fs::write(root.join("common/on_actions/a.txt"), "on_game_start = { events = { a.1 } }\n").unwrap();
        std::fs::write(root.join("common/on_actions/b.txt"), "on_game_start = { events = { b.1 } }\n").unwrap();
        std::fs::write(
            root.join("gfx/portraits/portraits/01_a.txt"),
            "portraits = { a = {} }\nportrait_groups = { ga = {} }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("gfx/portraits/portraits/01_b.txt"),
            "portraits = { b = {} }\nportrait_groups = { gb = {} }\n",
        )
        .unwrap();
        std::fs::write(root.join("gfx/portraits/asset_selectors/a_room.txt"), "room_selector = { default = \"a\" }\n").unwrap();
        std::fs::write(root.join("gfx/portraits/asset_selectors/b_room.txt"), "room_selector = { default = \"b\" }\n").unwrap();

        let res = validate_patch_at(&root, None).unwrap();
        assert!(res.ok, "{res:?}");
        assert!(res.cross_file_duplicates.is_empty(), "{res:?}");
        assert!(res.cross_file_conflicts.is_empty(), "{res:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn freshness_detects_drifted_provider_file() {
        let base = std::env::temp_dir().join(format!("dmctl-fresh-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let patch_root = base.join("patch");
        let mod_root = base.join("mod_a");
        std::fs::create_dir_all(patch_root.join("common/buildings")).unwrap();
        std::fs::create_dir_all(mod_root.join("common/buildings")).unwrap();

        let original_src = "b_lab = {\n\tcost = 100\n}\n";
        let old_hash = patch::fingerprint(original_src);
        let manifest = serde_json::json!({
            "merges": [{
                "category": "common/buildings",
                "key": "b_lab",
                "script": "b_lab = {\n\tcost = 200\n}",
                "sources": ["Mod A"],
                "file": "common/buildings/伞伞伞_drukhal_b_lab.txt",
                "prints": [{
                    "mod_id": "mod/ugc_1.mod",
                    "name": "Mod A",
                    "file": "common/buildings/00_b.txt",
                    "hash": old_hash
                }]
            }],
            "files": []
        });
        std::fs::write(patch_root.join("drukhal_merges.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();

        // Provider matches initially -> fresh.
        std::fs::write(mod_root.join("common/buildings/00_b.txt"), original_src).unwrap();
        let mut roots = HashMap::new();
        roots.insert("mod/ugc_1.mod".to_owned(), mod_root.clone());
        let fresh = freshness_at(&patch_root, &roots).unwrap();
        assert!(fresh.is_fresh);

        // Provider changes -> drifted.
        std::fs::write(mod_root.join("common/buildings/00_b.txt"), "b_lab = {\n\tcost = 150\n}\n").unwrap();
        let drifted = freshness_at(&patch_root, &roots).unwrap();
        assert!(!drifted.is_fresh);
        assert_eq!(drifted.drifted_count, 1);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stash_and_restore_round_trip() {
        let base = std::env::temp_dir().join(format!("dmctl-stash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let patch_root = base.join("patch");
        let staging_dir = base.join("stash/set1");
        std::fs::create_dir_all(patch_root.join("common/zones")).unwrap();
        let target_file = patch_root.join("common/zones/00_zones.txt");
        std::fs::write(&target_file, "zone_a = {}\n").unwrap();

        let stashed = stash_files_at(&patch_root, &staging_dir, "Corona", "set1", &["common/zones/00_zones.txt".to_owned()]).unwrap();
        assert_eq!(stashed.files.len(), 1);
        assert!(!target_file.exists());
        assert!(staging_dir.join("manifest.json").is_file());

        let restored = restore_files_at(&staging_dir, "set1").unwrap();
        assert_eq!(restored.restored_files, vec!["common/zones/00_zones.txt"]);
        assert!(target_file.is_file());
        assert!(!staging_dir.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_user_dir_prefers_override_and_discovers_proton_prefix() {
        let base = std::env::temp_dir().join(format!("dmctl-userdir-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let override_dir = base.join("custom_user");
        let game_dir = base.join("lib/steamapps/common/Stellaris");
        let proton_dir = base.join("lib/steamapps/compatdata/281990/pfx/drive_c/users/steamuser/Documents/Paradox Interactive/Stellaris");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::create_dir_all(&proton_dir).unwrap();

        let win_game = game::GameInstall {
            dir: game_dir.clone(),
            exe: game_dir.join("stellaris.exe"),
            args: Vec::new(),
            version: None,
            display_version: None,
        };
        assert_eq!(resolve_user_dir(Some(&override_dir), &[base.join("lib")], Some(&win_game)), override_dir);
        #[cfg(unix)]
        assert_eq!(resolve_user_dir(None, &[base.join("lib")], Some(&win_game)), proton_dir);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn load_collections_safe_preserves_corrupt_file_and_avoids_reset() {
        let base = std::env::temp_dir().join(format!("dmctl-collections-safe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join("collections.json");

        // Missing file initializes a default collection in memory without failing.
        let fresh = load_collections_safe(&path, vec!["mod/a.mod".to_owned()]).unwrap();
        assert_eq!(fresh.active(), &Collection::new(collections::DEFAULT, vec!["mod/a.mod".to_owned()]));

        // Corrupt JSON is moved aside with a unique .corrupt-* suffix and returns Err.
        let broken = "{ not valid json !!!";
        std::fs::write(&path, broken).unwrap();
        let err = load_collections_safe(&path, vec![]).unwrap_err();
        assert!(err.contains("backed up corrupt file"), "{err}");
        assert!(!path.exists());

        // Pre-seed another corrupt file and verify existing backups are never clobbered.
        let second_broken = "{ second broken json";
        std::fs::write(&path, second_broken).unwrap();
        let err2 = load_collections_safe(&path, vec![]).unwrap_err();
        assert!(err2.contains("backed up corrupt file"), "{err2}");

        let backups: Vec<String> = std::fs::read_dir(&base)
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with("collections.json.corrupt-")
                    .then(|| std::fs::read_to_string(e.path()).unwrap())
            })
            .collect();
        assert_eq!(backups.len(), 2);
        assert!(backups.contains(&broken.to_owned()));
        assert!(backups.contains(&second_broken.to_owned()));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn is_pinned_last_on_disk_reflects_initial_pin_state_without_double_pin() {
        let make_mod = |id: &str, pos: Option<usize>| mods::Mod {
            id: id.to_owned(),
            descriptor: mods::Descriptor {
                name: id.to_owned(),
                ..Default::default()
            },
            content: None,
            source: mods::Source::Local,
            load_position: pos,
            error: None,
            steam: None,
            requires: Vec::new(),
        };

        // Patch loaded before another mod: State::new pins it and sets dirty = true,
        // meaning disk still has it unpinned until saved.
        let patch_id = patch::Target::new("drukhal_patch_test", "Test").id();
        let unpinned = State::new(vec![make_mod(&patch_id, Some(0)), make_mod("mod/a.mod", Some(1))]);
        assert!(unpinned.dirty);
        assert!(!is_pinned_last_on_disk(&unpinned));

        // Patch already last on disk: dirty = false, pinned_last_on_disk = true.
        let pinned = State::new(vec![make_mod("mod/a.mod", Some(0)), make_mod(&patch_id, Some(1))]);
        assert!(!pinned.dirty);
        assert!(is_pinned_last_on_disk(&pinned));

        // No patch enabled -> false.
        let no_patch = State::new(vec![make_mod("mod/a.mod", Some(0))]);
        assert!(!no_patch.dirty);
        assert!(!is_pinned_last_on_disk(&no_patch));
    }

    #[test]
    fn regenerate_merges_atomic_aborts_before_touching_disk_on_invalid_script() {
        let base = std::env::temp_dir().join(format!("dmctl-regen-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let patch_root = base.join("patch");
        let target_a = patch_root.join("common/buildings/伞伞伞_drukhal_b_a.txt");
        std::fs::create_dir_all(target_a.parent().unwrap()).unwrap();
        std::fs::write(&target_a, "ORIGINAL_A\n").unwrap();

        let merges = vec![
            patch::Merge {
                category: "common/buildings".to_owned(),
                key: "b_a".to_owned(),
                script: "b_a = { cost = 10 }".to_owned(),
                sources: vec!["A".to_owned()],
                file: "common/buildings/伞伞伞_drukhal_b_a.txt".to_owned(),
                prints: vec![],
                game_version: None,
                scripts: vec![],
                accepted: None,
            },
            patch::Merge {
                category: "common/buildings".to_owned(),
                key: "b_bad".to_owned(),
                script: "b_bad = { unclosed = {".to_owned(),
                sources: vec!["B".to_owned()],
                file: "common/buildings/伞伞伞_drukhal_b_bad.txt".to_owned(),
                prints: vec![],
                game_version: None,
                scripts: vec![],
                accepted: None,
            },
        ];

        let err = regenerate_merges_atomic(&patch_root, &merges).unwrap_err();
        assert!(err.contains("Validation failed"), "{err}");
        assert_eq!(std::fs::read_to_string(&target_a).unwrap(), "ORIGINAL_A\n");
        let leftovers: Vec<_> = std::fs::read_dir(target_a.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("dmctl-tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stash_files_at_aborts_atomically_on_missing_file_and_deduplicates_paths() {
        let base = std::env::temp_dir().join(format!("dmctl-stash-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let patch_root = base.join("patch");
        let stash_root = base.join("stash");
        let staging_dir = stash_root.join("set_fail");
        std::fs::create_dir_all(patch_root.join("common/zones")).unwrap();
        let file_a = patch_root.join("common/zones/00_a.txt");
        std::fs::write(&file_a, "zone_a = {}\n").unwrap();

        // Missing second file must leave first file in patch_root and create no staging/temp dirs.
        let err = stash_files_at(
            &patch_root,
            &staging_dir,
            "Corona",
            "set_fail",
            &["common/zones/00_a.txt".to_owned(), "common/zones/missing.txt".to_owned()],
        )
        .unwrap_err();
        assert!(err.contains("not found"), "{err}");
        assert!(file_a.is_file());
        assert!(!staging_dir.exists());
        assert!(!stash_root.exists());

        // Duplicate file path arguments stash once and restore cleanly.
        let ok_staging = stash_root.join("set_dup");
        let stashed = stash_files_at(
            &patch_root,
            &ok_staging,
            "Corona",
            "set_dup",
            &["common/zones/00_a.txt".to_owned(), "./common/zones/00_a.txt".to_owned()],
        );
        // `./common/...` is rejected by validate_rel_path (CurDir), so pass exact duplicate.
        assert!(stashed.is_err());
        let stashed = stash_files_at(
            &patch_root,
            &ok_staging,
            "Corona",
            "set_dup",
            &["common/zones/00_a.txt".to_owned(), "common/zones/00_a.txt".to_owned()],
        )
        .unwrap();
        assert_eq!(stashed.files.len(), 1);
        assert!(!file_a.exists());

        let restored = restore_files_at(&ok_staging, "set_dup").unwrap();
        assert_eq!(restored.restored_files, vec!["common/zones/00_a.txt"]);
        assert_eq!(std::fs::read_to_string(&file_a).unwrap(), "zone_a = {}\n");

        let _ = std::fs::remove_dir_all(&base);
    }
}
