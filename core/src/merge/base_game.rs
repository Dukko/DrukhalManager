//! Copies of the base game's script objects, one per game version, so the
//! objects mods replace can be checked after a game update: when Paradox
//! changes an object a mod ships its own copy of, the mod keeps loading the
//! old one and the game's change is silently lost.
//!
//! The copies hold full object texts, not hashes, because showing what the
//! game changed (and merging it into the mod's copy later) needs the old
//! text.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};

use super::conflicts::{self, Definition, ObjectConflict};
use super::source;
use crate::paradox::script;

/// How many versions are kept on disk; older ones are deleted.
const KEEP: usize = 3;

/// The format of the saved file. Bump it when the parser or what a snapshot
/// holds changes, so old copies are retaken instead of staying in use.
const VERSION: u32 = 1;

/// The base game's script objects in one version.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub version: String,
    /// By "category\tkey": where it's defined and its text.
    objects: BTreeMap<String, Saved>,
}

/// The file as saved, with its format version.
#[derive(Serialize)]
struct StoredRef<'a> {
    format: u32,
    version: &'a str,
    objects: &'a BTreeMap<String, Saved>,
}

/// The file as read; `format` is 0 for files from before it was written.
#[derive(Deserialize)]
struct Stored {
    #[serde(default)]
    format: u32,
    version: String,
    #[serde(default)]
    objects: BTreeMap<String, Saved>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// Relative to the game folder, `/`-separated.
    pub file: String,
    pub text: String,
}

fn id(category: &str, key: &str) -> String {
    format!("{category}\t{key}")
}

impl Snapshot {
    pub fn get(&self, category: &str, key: &str) -> Option<&Saved> {
        self.objects.get(&id(category, key))
    }

    /// The base game's copy of inline script `name`, if this version has it.
    pub fn script(&self, name: &str) -> Option<&Saved> {
        self.get("common/inline_scripts", name)
    }

    /// The text of every object, for collecting the game's keywords.
    pub fn texts(&self) -> impl Iterator<Item = &str> {
        self.objects.values().map(|s| s.text.as_str())
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.objects.len()
    }

    /// Writes the snapshot, gzip-compressed, replacing any of the same version.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let path = path(dir, &self.version);
        let tmp = path.with_extension("tmp");
        let stored = StoredRef {
            format: VERSION,
            version: &self.version,
            objects: &self.objects,
        };
        let mut encoder = GzEncoder::new(std::fs::File::create(&tmp)?, Compression::default());
        encoder.write_all(&serde_json::to_vec(&stored).map_err(io::Error::other)?)?;
        encoder.finish()?;
        crate::platform::rename(tmp, path)
    }
}

/// Reads the script objects of the game in `game_dir`. Localisation, and
/// the folders the game merges instead of overriding, are left out.
#[cfg(test)]
pub fn take(game_dir: &Path, version: &str) -> Snapshot {
    collect(game_dir, version).snapshot
}

/// As [`take`], also giving how many files were read.
#[cfg(test)]
pub fn take_counting(game_dir: &Path, version: &str) -> (Snapshot, usize) {
    let taken = collect(game_dir, version);
    (taken.snapshot, taken.files)
}

/// A snapshot being taken, and how much of the game couldn't be read.
struct Taken {
    snapshot: Snapshot,
    files: usize,
    unreadable: usize,
}

fn collect(game_dir: &Path, version: &str) -> Taken {
    let mut files = Vec::new();
    let mut unreadable = 0;
    for folder in ["common", "events"] {
        let dir = game_dir.join(folder);
        if dir.is_dir() && conflicts::walk(game_dir, &dir, &mut files).is_err() {
            unreadable += 1;
        }
    }
    // The game reads a folder's files in name order; which definition of a
    // key it keeps depends on that order.
    let stem = |p: &str| {
        let name = p.rsplit('/').next().unwrap_or(p);
        name.rsplit_once('.').map_or(name, |(s, _)| s).to_owned()
    };
    let mut by_category: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for file in files {
        match conflicts::object_category(&file) {
            Some(c) if c != "localisation" => by_category.entry(c).or_default().push(file),
            _ => {}
        }
    }
    let mut objects = BTreeMap::new();
    let mut read = 0;
    for (category, mut files) in by_category {
        files.sort_by_key(|f| stem(f));
        if !conflicts::is_fios(&category) {
            files.reverse();
        }
        // The files are now in priority order: the first definition seen wins.
        for file in files {
            let Ok(bytes) = std::fs::read(game_dir.join(&file)) else {
                unreadable += 1;
                continue;
            };
            read += 1;
            let text = String::from_utf8_lossy(&bytes);
            let src = text.trim_start_matches('\u{feff}');
            for (key, text) in source::index(&category, src) {
                objects.entry(id(&category, &key)).or_insert_with(|| Saved { file: file.clone(), text });
            }
        }
    }
    // Inline scripts have no single object key, so store each file whole by
    // its script name; game updates can then be applied to mod replacements.
    let inline_dir = game_dir.join("common/inline_scripts");
    if inline_dir.is_dir() {
        let mut scripts = Vec::new();
        if conflicts::walk(game_dir, &inline_dir, &mut scripts).is_ok() {
            for file in scripts {
                let Ok(bytes) = std::fs::read(game_dir.join(&file)) else {
                    unreadable += 1;
                    continue;
                };
                let name = file.strip_prefix("common/inline_scripts/").unwrap_or(&file);
                let name = if conflicts::PATHS_CASE_SENSITIVE {
                    name.strip_suffix(".txt").unwrap_or(name)
                } else {
                    name.strip_suffix(".txt").or_else(|| name.strip_suffix(".TXT")).unwrap_or(name)
                }
                .to_owned();
                let text = String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}').to_owned();
                objects.entry(id("common/inline_scripts", &name)).or_insert(Saved { file, text });
                read += 1;
            }
        }
    }
    Taken {
        snapshot: Snapshot {
            version: version.to_owned(),
            objects,
        },
        files: read,
        unreadable,
    }
}

pub fn dir() -> PathBuf {
    crate::platform::cache_dir().join("base-game")
}

fn path(dir: &Path, version: &str) -> PathBuf {
    let safe: String = version
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    dir.join(format!("{safe}.json.gz"))
}

fn read(path: &Path) -> Option<Snapshot> {
    let mut json = Vec::new();
    GzDecoder::new(std::fs::File::open(path).ok()?).read_to_end(&mut json).ok()?;
    let stored: Stored = serde_json::from_slice(&json).ok()?;
    // A file from an older parser isn't used: its objects may be incomplete
    // or mean something else now, so it would need retaking anyway.
    (stored.format == VERSION).then_some(Snapshot {
        version: stored.version,
        objects: stored.objects,
    })
}

/// The saved snapshot of `version`; `None` if there isn't one or it can't
/// be read.
pub fn load(dir: &Path, version: &str) -> Option<Snapshot> {
    read(&path(dir, version))
}

fn saved_files(dir: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".json.gz"))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .collect()
}

/// The numbers in a game version, so that `v4.10.0` sorts after `v4.9.2`.
fn version_key(version: &str) -> Vec<u64> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|n| !n.is_empty())
        .filter_map(|n| n.parse().ok())
        .collect()
}

/// The saved snapshots' files, newest game version first.
fn by_version(dir: &Path) -> Vec<(PathBuf, Vec<u64>)> {
    let mut saved: Vec<(PathBuf, Vec<u64>)> = saved_files(dir)
        .into_iter()
        .map(|(p, _)| {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let key = version_key(name.trim_end_matches(".json.gz"));
            (p, key)
        })
        .collect();
    saved.sort_by(|a, b| b.1.cmp(&a.1));
    saved
}

/// Deletes snapshots down to [`KEEP`], never `version`'s own: the newest
/// older versions go last, and versions newer than `version` (after a game
/// rollback) go first.
fn prune(dir: &Path, version: &str) {
    let (own_file, own) = (path(dir, version), version_key(version));
    let (mut older, mut newer): (Vec<_>, Vec<_>) = by_version(dir).into_iter().filter(|(p, _)| *p != own_file).partition(|(_, key)| *key < own);
    newer.reverse();
    older.extend(newer);
    for (old, _) in older.into_iter().skip(KEEP - 1) {
        let _ = std::fs::remove_file(old);
    }
}

/// The snapshot of `version`, taken and saved first if there isn't one. A
/// walk with unreadable files isn't saved: it would stay in use for this
/// version forever.
pub fn ensure(dir: &Path, game_dir: &Path, version: &str) -> io::Result<Snapshot> {
    if let Some(found) = load(dir, version) {
        return Ok(found);
    }
    let taken = collect(game_dir, version);
    if taken.unreadable > 0 {
        crate::diagnostics::log!(
            "scan",
            "Not saving the base game snapshot for {version}: {count} files couldn't be read",
            count = taken.unreadable
        );
        return Ok(taken.snapshot);
    }
    taken.snapshot.save(dir)?;
    crate::diagnostics::log!("scan", "Saved the base game snapshot for {version} ({files} files read)", files = taken.files);
    prune(dir, version);
    Ok(taken.snapshot)
}

/// Every saved snapshot of a game version older than `version`, newest
/// first, each read only when reached.
pub fn older(dir: &Path, version: &str) -> impl Iterator<Item = Snapshot> {
    let own = version_key(version);
    let version = version.to_owned();
    by_version(dir)
        .into_iter()
        .filter(move |(_, key)| *key < own)
        .filter_map(|(p, _)| read(&p))
        .filter(move |s| s.version != version)
}

/// The newest saved snapshot of an older game version.
pub fn previous(dir: &Path, version: &str) -> Option<Snapshot> {
    older(dir, version).next()
}

/// An object an enabled mod replaces whose base-game version changed
/// between two game versions, with the mod's copy still the one used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Behind {
    pub category: String,
    pub key: String,
    /// The scanned position of the mod whose copy the game uses.
    pub mod_position: usize,
    /// The mod's file, relative to its root.
    pub file: String,
    /// The game's version before and after; `now` is `None` if the
    /// update removed it.
    pub was: Saved,
    pub now: Option<Saved>,
}

/// Whether two object texts say the same, ignoring whitespace and comments.
fn same(a: &str, b: &str) -> bool {
    match (script::parse(a), script::parse(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a.trim() == b.trim(),
    }
}

#[cfg(test)]
pub fn behind(previous: &Snapshot, current: &Snapshot, defined: &BTreeMap<(String, String), Vec<Definition>>, roots: &[Option<PathBuf>]) -> Vec<Behind> {
    behind_counting(previous, current, defined, roots).0
}

/// As [`behind`], also giving how many objects were skipped because the
/// mod's file, or the object in it, couldn't be read.
pub fn behind_counting(
    previous: &Snapshot,
    current: &Snapshot,
    defined: &BTreeMap<(String, String), Vec<Definition>>,
    roots: &[Option<PathBuf>],
) -> (Vec<Behind>, usize) {
    behind_counting_inner(previous, current, defined, None, None, roots)
}

/// Like [`behind_counting`], using `report`'s VFS shippers and `replace_path`
/// rules so VFS-shadowed mod definitions and replaced vanilla files are
/// resolved accurately.
pub fn behind_counting_for_report(previous: &Snapshot, current: &Snapshot, report: &conflicts::Report, roots: &[Option<PathBuf>]) -> (Vec<Behind>, usize) {
    behind_counting_inner(previous, current, &report.defined, Some(&report.shippers), Some(&report.replace_paths), roots)
}

fn behind_counting_inner(
    previous: &Snapshot,
    current: &Snapshot,
    defined: &BTreeMap<(String, String), Vec<Definition>>,
    shippers: Option<&BTreeMap<String, Vec<(usize, String)>>>,
    replace_paths: Option<&[Vec<String>]>,
    roots: &[Option<PathBuf>],
) -> (Vec<Behind>, usize) {
    let mut found = Vec::new();
    let mut unreadable = 0;
    let files = source::Files::default();
    for ((category, key), definitions) in defined {
        if category == "localisation" {
            continue;
        }
        let Some(was) = previous.get(category, key) else { continue };
        let now = current.get(category, key);
        if now.is_some_and(|n| same(&was.text, &n.text)) {
            continue;
        }
        // Model the game as one more mod, loaded first, only when `current`
        // still defines the object and no mod replaces its file or folder.
        let mut all = Vec::new();
        if let Some(now_saved) = now {
            let vanilla_file = &now_saved.file;
            let file_key = conflicts::vfs_path_key(vanilla_file);
            let shadowed_by_def = definitions.iter().any(|d| conflicts::vfs_paths_equal(&d.file, vanilla_file));
            let shadowed_by_shipper = shippers.is_some_and(|s| s.contains_key(&file_key));
            let shadowed_by_replace_path = replace_paths.is_some_and(|rps| {
                rps.iter().any(|paths| {
                    paths
                        .iter()
                        .any(|r| conflicts::vfs_paths_equal(r.trim_matches('/'), category) || conflicts::is_under(category, r))
                })
            });
            if !shadowed_by_def && !shadowed_by_shipper && !shadowed_by_replace_path {
                all.push(Definition {
                    mod_position: 0,
                    file: vanilla_file.clone(),
                });
            }
        }
        for d in definitions {
            if let Some(s) = shippers
                && s.get(&conflicts::vfs_path_key(&d.file))
                    .and_then(|v| v.last())
                    .is_some_and(|&(last_mod, _)| last_mod != d.mod_position)
            {
                continue;
            }
            all.push(Definition {
                mod_position: d.mod_position + 1,
                file: d.file.clone(),
            });
        }
        let conflict = ObjectConflict {
            category: category.clone(),
            key: key.clone(),
            definitions: all,
        };
        let Some((winner, _)) = conflict.winner() else { continue };
        let winner = &conflict.definitions[winner];
        if winner.mod_position == 0 {
            continue;
        }
        let position = winner.mod_position - 1;
        // Many objects come from the same file: each is read and parsed once.
        let mod_text = roots
            .get(position)
            .and_then(Option::as_ref)
            .and_then(|root| files.object(root, &winner.file, category, key));
        let Some(mod_text) = mod_text else {
            unreadable += 1;
            continue;
        };
        if now.is_some_and(|n| same(&mod_text, &n.text)) {
            continue;
        }
        found.push(Behind {
            category: category.clone(),
            key: key.clone(),
            mod_position: position,
            file: winner.file.clone(),
            was: was.clone(),
            now: now.cloned(),
        });
    }
    found.sort_by(|a, b| (a.mod_position, &a.category, &a.key).cmp(&(b.mod_position, &b.category, &b.key)));
    (found, unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, files: &[(&str, &str)]) {
        for (path, contents) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drukhal-base-game-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn snapshot(version: &str, objects: &[(&str, &str, &str, &str)]) -> Snapshot {
        Snapshot {
            version: version.to_owned(),
            objects: objects
                .iter()
                .map(|(c, k, f, t)| {
                    (
                        id(c, k),
                        Saved {
                            file: (*f).to_owned(),
                            text: (*t).to_owned(),
                        },
                    )
                })
                .collect(),
        }
    }

    /// Definitions as the scan finds them, for one mod at position 0.
    fn defined(entries: &[(&str, &str, &str)]) -> BTreeMap<(String, String), Vec<Definition>> {
        entries
            .iter()
            .map(|(c, k, f)| {
                (
                    (c.to_string(), k.to_string()),
                    vec![Definition {
                        mod_position: 0,
                        file: f.to_string(),
                    }],
                )
            })
            .collect()
    }

    #[test]
    fn snapshots_script_objects_but_not_localisation_or_merged_folders() {
        let dir = temp("take");
        write(
            &dir,
            &[
                ("common/technology/00_tech.txt", "tech_a = { cost = 1 }\ntech_b = { cost = 2 }\n"),
                ("events/a.txt", "namespace = a\ncountry_event = { id = a.1 }\n"),
                ("common/on_actions/00.txt", "on_game_start = { events = { a.1 } }\n"),
                ("localisation/english/x_l_english.yml", "l_english:\n k: \"v\"\n"),
            ],
        );
        let snap = take(&dir, "v1");
        assert_eq!(snap.len(), 3);
        assert_eq!(
            snap.get("common/technology", "tech_a"),
            Some(&Saved {
                file: "common/technology/00_tech.txt".into(),
                text: "tech_a = { cost = 1 }".into()
            })
        );
        assert_eq!(snap.get("common/technology", "tech_b").unwrap().text, "tech_b = { cost = 2 }");
        assert_eq!(snap.get("events", "a.1").unwrap().file, "events/a.txt");
        assert_eq!(snap.get("events", "a.1").unwrap().text, "country_event = { id = a.1 }");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshots_inline_scripts_by_name() {
        let game = temp("inline");
        write(
            &game,
            &[
                ("common/inline_scripts/MECR/factions/imperialist_460.txt", "demand = { value = 1 }"),
                ("common/pop_faction_types/00_imperialist.txt", "imperialist = { }"),
            ],
        );
        let snap = take(&game, "v");
        let script = snap.script("MECR/factions/imperialist_460").expect("script recorded");
        assert_eq!(script.text, "demand = { value = 1 }");
        assert_eq!(script.file, "common/inline_scripts/MECR/factions/imperialist_460.txt");
        std::fs::remove_dir_all(game).unwrap();
    }

    #[test]
    fn round_trips_through_the_cache_folder() {
        let game = temp("rt-game");
        let cache = temp("rt-cache");
        write(&game, &[("common/technology/00_tech.txt", "tech_a = { cost = 1 }\n")]);
        let snap = take(&game, "v1.2");
        snap.save(&cache).unwrap();
        let loaded = load(&cache, "v1.2").unwrap();
        assert_eq!(loaded.version, "v1.2");
        assert_eq!(loaded.objects, snap.objects);
        let bytes = std::fs::read(path(&cache, "v1.2")).unwrap();
        assert_eq!(&bytes[..2], &[0x1f, 0x8b]);
        assert!(load(&cache, "v9").is_none());
        let _ = std::fs::remove_dir_all(&game);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn rejects_snapshots_from_an_older_format() {
        let cache = temp("format-cache");
        let snap = snapshot(
            "v1",
            &[("common/technology", "tech_a", "common/technology/00_tech.txt", "tech_a = { cost = 1 }")],
        );
        snap.save(&cache).unwrap();
        assert!(load(&cache, "v1").is_some());

        // As written before the format was recorded.
        let legacy = serde_json::json!({ "version": "v1", "objects": {} });
        let mut encoder = GzEncoder::new(std::fs::File::create(path(&cache, "v1")).unwrap(), Compression::default());
        encoder.write_all(legacy.to_string().as_bytes()).unwrap();
        encoder.finish().unwrap();
        assert!(load(&cache, "v1").is_none(), "retaken rather than trusted");
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    #[cfg(unix)]
    fn doesnt_save_a_snapshot_after_a_read_failure() {
        use std::os::unix::fs::PermissionsExt;
        let game = temp("unreadable-game");
        let cache = temp("unreadable-cache");
        write(&game, &[("common/technology/00_tech.txt", "tech_a = { cost = 1 }\n")]);
        let file = game.join("common/technology/00_tech.txt");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&file).is_ok() {
            // Running as root, where permissions don't stop reads.
            let _ = std::fs::remove_dir_all(&game);
            let _ = std::fs::remove_dir_all(&cache);
            return;
        }
        let snapshot = ensure(&cache, &game, "v1").unwrap();
        assert_eq!(snapshot.len(), 0);
        assert!(saved_files(&cache).is_empty(), "an incomplete walk mustn't stay in use");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _ = std::fs::remove_dir_all(&game);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn orders_older_snapshots_by_game_version_not_save_time() {
        let game = temp("order-game");
        let cache = temp("order-cache");
        write(&game, &[("common/technology/00_tech.txt", "tech_a = { cost = 1 }\n")]);
        for version in ["v4.9.2", "v4.10.0", "v4.8.0"] {
            ensure(&cache, &game, version).unwrap();
        }
        // The oldest version was saved last.
        let file = std::fs::File::options().write(true).open(path(&cache, "v4.8.0")).unwrap();
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(100)).unwrap();
        let older: Vec<String> = older(&cache, "v4.11.0").map(|s| s.version).collect();
        assert_eq!(older, ["v4.10.0", "v4.9.2", "v4.8.0"]);
        assert_eq!(previous(&cache, "v4.10.0").unwrap().version, "v4.9.2");
        let _ = std::fs::remove_dir_all(&game);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn never_prunes_the_installed_versions_snapshot_after_a_rollback() {
        let game = temp("rollback-game");
        let cache = temp("rollback-cache");
        write(&game, &[("common/technology/00_tech.txt", "tech_a = { cost = 1 }\n")]);
        for version in ["v4.6.0", "v4.7.0", "v4.8.0"] {
            ensure(&cache, &game, version).unwrap();
        }
        ensure(&cache, &game, "v4.5.3").unwrap();
        assert!(path(&cache, "v4.5.3").is_file());
        assert!(!path(&cache, "v4.8.0").exists());
        let before = std::fs::metadata(path(&cache, "v4.5.3")).unwrap().modified().unwrap();
        write(&game, &[("common/technology/00_tech.txt", "tech_a = { cost = 2 }\n")]);
        let again = ensure(&cache, &game, "v4.5.3").unwrap();
        assert_eq!(again.get("common/technology", "tech_a").unwrap().text, "tech_a = { cost = 1 }");
        assert_eq!(std::fs::metadata(path(&cache, "v4.5.3")).unwrap().modified().unwrap(), before);
        let _ = std::fs::remove_dir_all(&game);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn keeps_three_snapshots_and_finds_the_previous_one() {
        let game = temp("keep-game");
        let cache = temp("keep-cache");
        write(&game, &[("common/technology/00_tech.txt", "tech_a = { cost = 1 }\n")]);
        let base = std::time::SystemTime::now() - std::time::Duration::from_secs(1000);
        for (i, version) in ["v1", "v2", "v3", "v4"].iter().enumerate() {
            // `ensure` prunes right after saving, so set each time before the next.
            ensure(&cache, &game, version).unwrap();
            let file = std::fs::File::options().write(true).open(path(&cache, version)).unwrap();
            file.set_modified(base + std::time::Duration::from_secs(i as u64 * 10)).unwrap();
        }
        // v4 was saved with the newest mtime only after pruning ran, so prune once more.
        prune(&cache, "v4");
        assert_eq!(saved_files(&cache).len(), 3);
        assert!(load(&cache, "v1").is_none());
        assert_eq!(previous(&cache, "v4").unwrap().version, "v3");
        let _ = std::fs::remove_dir_all(&game);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn lists_objects_a_mod_replaces_that_the_update_changed() {
        let dir = temp("behind1");
        write(&dir, &[("m/common/technology/zz_mod.txt", "tech_a = { cost = 1 }\n")]);
        let was = snapshot(
            "v1",
            &[("common/technology", "tech_a", "common/technology/00_tech.txt", "tech_a = { cost = 1 }")],
        );
        let now = snapshot(
            "v2",
            &[("common/technology", "tech_a", "common/technology/00_tech.txt", "tech_a = { cost = 2 }")],
        );
        let found = behind(
            &was,
            &now,
            &defined(&[("common/technology", "tech_a", "common/technology/zz_mod.txt")]),
            &[Some(dir.join("m"))],
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].key, "tech_a");
        assert_eq!(found[0].mod_position, 0);
        assert_eq!(found[0].file, "common/technology/zz_mod.txt");
        assert_eq!(found[0].now.as_ref().unwrap().text, "tech_a = { cost = 2 }");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ignores_objects_the_update_left_alone() {
        let dir = temp("behind2");
        write(&dir, &[("m/common/technology/zz_mod.txt", "tech_a = { cost = 1 }\n")]);
        let was = snapshot(
            "v1",
            &[("common/technology", "tech_a", "common/technology/00_tech.txt", "tech_a = { cost = 1 }")],
        );
        let now = snapshot(
            "v2",
            &[(
                "common/technology",
                "tech_a",
                "common/technology/00_tech.txt",
                "# note\ntech_a = {\n  cost = 1 # same\n}",
            )],
        );
        assert!(
            behind(
                &was,
                &now,
                &defined(&[("common/technology", "tech_a", "common/technology/zz_mod.txt")]),
                &[Some(dir.join("m"))]
            )
            .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ignores_a_mod_that_already_matches_the_new_game() {
        let dir = temp("behind3");
        write(&dir, &[("m/common/technology/zz_mod.txt", "tech_a = { cost = 2 }\n")]);
        let was = snapshot(
            "v1",
            &[("common/technology", "tech_a", "common/technology/00_tech.txt", "tech_a = { cost = 1 }")],
        );
        let now = snapshot(
            "v2",
            &[("common/technology", "tech_a", "common/technology/00_tech.txt", "tech_a = { cost = 2 }")],
        );
        assert!(
            behind(
                &was,
                &now,
                &defined(&[("common/technology", "tech_a", "common/technology/zz_mod.txt")]),
                &[Some(dir.join("m"))]
            )
            .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_objects_the_update_removed() {
        let dir = temp("behind4");
        write(&dir, &[("m/common/technology/zz_mod.txt", "tech_a = { cost = 1 }\n")]);
        let was = snapshot(
            "v1",
            &[("common/technology", "tech_a", "common/technology/00_tech.txt", "tech_a = { cost = 1 }")],
        );
        let now = snapshot("v2", &[]);
        let found = behind(
            &was,
            &now,
            &defined(&[("common/technology", "tech_a", "common/technology/zz_mod.txt")]),
            &[Some(dir.join("m"))],
        );
        assert_eq!(found.len(), 1);
        assert!(found[0].now.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn respects_which_copy_the_game_uses() {
        let dir = temp("behind5");
        write(
            &dir,
            &[
                ("m/common/solar_system_initializers/zz.txt", "init_a = { class = rl_standard_stars }\n"),
                (
                    "n/common/solar_system_initializers/00_initializers.txt",
                    "init_a = { class = rl_standard_stars }\n",
                ),
                ("m/common/traits/zz.txt", "trait_a = { cost = 1 }\n"),
            ],
        );
        let was = snapshot(
            "v1",
            &[
                (
                    "common/solar_system_initializers",
                    "init_a",
                    "common/solar_system_initializers/00_initializers.txt",
                    "init_a = { class = rl_standard_stars }",
                ),
                ("common/traits", "trait_a", "common/traits/00_traits.txt", "trait_a = { cost = 1 }"),
            ],
        );
        let now = snapshot(
            "v2",
            &[
                (
                    "common/solar_system_initializers",
                    "init_a",
                    "common/solar_system_initializers/00_initializers.txt",
                    "init_a = { class = rl_binary_stars }",
                ),
                ("common/traits", "trait_a", "common/traits/00_traits.txt", "trait_a = { cost = 2 }"),
            ],
        );
        // FIOS folder keeps the first definition, and `00_initializers` sorts before `zz`.
        let loses = behind(
            &was,
            &now,
            &defined(&[("common/solar_system_initializers", "init_a", "common/solar_system_initializers/zz.txt")]),
            &[Some(dir.join("m"))],
        );
        assert!(loses.is_empty());
        // A mod file at the game's own path replaces it.
        let wins = behind(
            &was,
            &now,
            &defined(&[(
                "common/solar_system_initializers",
                "init_a",
                "common/solar_system_initializers/00_initializers.txt",
            )]),
            &[Some(dir.join("n"))],
        );
        assert_eq!(wins.len(), 1);
        // LIOS folder (`common/traits`) lets later `zz.txt` override `00_traits.txt`.
        let trait_wins = behind(
            &was,
            &now,
            &defined(&[("common/traits", "trait_a", "common/traits/zz.txt")]),
            &[Some(dir.join("m"))],
        );
        assert_eq!(trait_wins.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reports_removed_vanilla_objects_in_fios_and_lios_folders() {
        let dir = temp("behind-removed-fios-lios");
        write(
            &dir,
            &[
                ("m/common/solar_system_initializers/zz.txt", "init_a = { class = rl_standard_stars }\n"),
                ("m/common/technology/00_mod.txt", "tech_a = { cost = 1 }\n"),
            ],
        );
        let was = snapshot(
            "v1",
            &[
                (
                    "common/solar_system_initializers",
                    "init_a",
                    "common/solar_system_initializers/00_initializers.txt",
                    "init_a = { class = rl_standard_stars }",
                ),
                ("common/technology", "tech_a", "common/technology/zz_old.txt", "tech_a = { cost = 1 }"),
            ],
        );
        let now = snapshot("v2", &[]);
        let found = behind(
            &was,
            &now,
            &defined(&[
                ("common/solar_system_initializers", "init_a", "common/solar_system_initializers/zz.txt"),
                ("common/technology", "tech_a", "common/technology/00_mod.txt"),
            ]),
            &[Some(dir.join("m"))],
        );
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.iter().any(|b| b.key == "init_a" && b.now.is_none()));
        assert!(found.iter().any(|b| b.key == "tech_a" && b.now.is_none()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn behind_counting_for_report_ignores_vfs_shadowed_mod_and_respects_replace_path() {
        let dir = temp("behind-report-vfs-rp");
        // Mod 0 defines `tech_shadowed` in `00_m.txt`, Mod 1 replaces `00_m.txt`
        // without `tech_shadowed`. Mod 1 also uses `replace_path = "common/traits"`
        // and defines `trait_a` in `00_mod.txt` (which sorts before vanilla `zz_traits.txt`).
        write(
            &dir,
            &[
                ("m0/common/technology/00_m.txt", "tech_shadowed = { cost = 1 }\n"),
                ("m1/common/technology/00_m.txt", "tech_other = { cost = 2 }\n"),
                ("m1/common/traits/00_mod.txt", "trait_a = { cost = 1 }\n"),
            ],
        );
        let inputs = vec![
            conflicts::ModInput {
                root: Some(dir.join("m0")),
                replace_path: vec![],
            },
            conflicts::ModInput {
                root: Some(dir.join("m1")),
                replace_path: vec!["common/traits".to_owned()],
            },
        ];
        let report = conflicts::analyze(&inputs, None);
        let roots: Vec<Option<PathBuf>> = inputs.iter().map(|i| i.root.clone()).collect();

        let was = snapshot(
            "v1",
            &[
                (
                    "common/technology",
                    "tech_shadowed",
                    "common/technology/00_van.txt",
                    "tech_shadowed = { cost = 1 }",
                ),
                ("common/traits", "trait_a", "common/traits/zz_traits.txt", "trait_a = { cost = 1 }"),
            ],
        );
        let now = snapshot(
            "v2",
            &[
                (
                    "common/technology",
                    "tech_shadowed",
                    "common/technology/00_van.txt",
                    "tech_shadowed = { cost = 2 }",
                ),
                ("common/traits", "trait_a", "common/traits/zz_traits.txt", "trait_a = { cost = 2 }"),
            ],
        );

        let (found, unreadable) = behind_counting_for_report(&was, &now, &report, &roots);
        assert_eq!(unreadable, 0);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].key, "trait_a");
        assert_eq!(found[0].mod_position, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reads the real game: how long a snapshot takes and how big it is.
    /// `DRUKHAL_GAME=<game folder> cargo test --release base_game_snapshot_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn base_game_snapshot_cost() {
        let Some(game) = std::env::var_os("DRUKHAL_GAME") else {
            println!("DRUKHAL_GAME is not set");
            return;
        };
        let started = std::time::Instant::now();
        let (snap, files) = take_counting(Path::new(&game), "measure");
        let seconds = started.elapsed().as_secs_f64();
        let cache = temp("cost");
        snap.save(&cache).unwrap();
        let gz = std::fs::metadata(path(&cache, "measure")).unwrap().len();
        println!("SNAPSHOT objects={} files_read={files} seconds={seconds:.1} gz_bytes={gz}", snap.len());
        let _ = std::fs::remove_dir_all(&cache);
    }

    /// What the check adds to every scan once an older snapshot exists:
    /// loading both snapshots and comparing them against all Workshop mods.
    /// `DRUKHAL_GAME=<game folder> DRUKHAL_WORKSHOP=<workshop folder> cargo test --release base_game_check_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn base_game_check_cost() {
        let (Some(game), Some(workshop)) = (std::env::var_os("DRUKHAL_GAME"), std::env::var_os("DRUKHAL_WORKSHOP")) else {
            println!("DRUKHAL_GAME or DRUKHAL_WORKSHOP is not set");
            return;
        };
        let now = take(Path::new(&game), "vnow");
        let mut folders: Vec<PathBuf> = std::fs::read_dir(&workshop)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        folders.sort();
        let inputs: Vec<conflicts::ModInput> = folders
            .iter()
            .map(|f| conflicts::ModInput {
                root: Some(f.clone()),
                replace_path: Vec::new(),
            })
            .collect();
        let roots: Vec<Option<PathBuf>> = folders.iter().cloned().map(Some).collect();
        let report = conflicts::analyze(&inputs, None);

        // The older copy differs from the current one only by a comment, like
        // an update that left most objects alone.
        let mut old = Snapshot {
            version: "vold".into(),
            objects: BTreeMap::new(),
        };
        for (key, saved) in &now.objects {
            old.objects.insert(
                key.clone(),
                Saved {
                    file: saved.file.clone(),
                    text: format!("{}\n# old", saved.text),
                },
            );
        }
        let cache = temp("check-cost");
        now.save(&cache).unwrap();
        old.save(&cache).unwrap();
        let file = std::fs::File::options().write(true).open(path(&cache, "vold")).unwrap();
        file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(1000)).unwrap();

        let best = |mut run: Box<dyn FnMut()>| {
            (0..3)
                .map(|_| {
                    let started = std::time::Instant::now();
                    run();
                    started.elapsed().as_secs_f64() * 1000.0
                })
                .fold(f64::MAX, f64::min)
        };
        let load_ms = best(Box::new(|| drop(std::hint::black_box(load(&cache, "vnow")))));
        let previous_ms = best(Box::new(|| drop(std::hint::black_box(previous(&cache, "vnow")))));
        let behind_ms = best(Box::new(|| drop(std::hint::black_box(behind_counting(&old, &now, &report.defined, &roots)))));
        let overlapping = report.defined.keys().filter(|(c, k)| old.get(c, k).is_some()).count();
        println!("COST load_ms={load_ms:.1} previous_ms={previous_ms:.1} behind_ms={behind_ms:.1} overlapping_keys={overlapping}");
        let _ = std::fs::remove_dir_all(&cache);
    }

    /// Pretends the real game was updated: an older copy of it differs from
    /// the current one in 5 objects that Workshop mods also define, and only
    /// by comments in every other one. Reads the game and the mods only.
    /// `DRUKHAL_GAME=<game folder> DRUKHAL_WORKSHOP=<workshop folder> cargo test --release simulated_update_on_the_real_game -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn simulated_update_on_the_real_game() {
        let (Some(game), Some(workshop)) = (std::env::var_os("DRUKHAL_GAME"), std::env::var_os("DRUKHAL_WORKSHOP")) else {
            println!("DRUKHAL_GAME or DRUKHAL_WORKSHOP is not set");
            return;
        };
        let now = take(Path::new(&game), "vnow");
        let mut folders: Vec<PathBuf> = std::fs::read_dir(&workshop)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        folders.sort();
        let inputs: Vec<conflicts::ModInput> = folders
            .iter()
            .map(|f| conflicts::ModInput {
                root: Some(f.clone()),
                replace_path: Vec::new(),
            })
            .collect();
        let roots: Vec<Option<PathBuf>> = folders.iter().cloned().map(Some).collect();
        let report = conflicts::analyze(&inputs, None);

        // The text a mod's copy has, if the object can be read from it.
        let mod_text = |category: &str, key: &str, d: &Definition| {
            let bytes = std::fs::read(roots[d.mod_position].as_ref()?.join(&d.file)).ok()?;
            source::extract(category, key, String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}'))
        };
        // Five objects whose first mod definition differs from the new game's,
        // so there is something to find.
        let mut changed = Vec::new();
        for ((category, key), definitions) in &report.defined {
            if changed.len() == 5 {
                break;
            }
            let Some(game_copy) = now.get(category, key) else { continue };
            if definitions
                .iter()
                .any(|d| mod_text(category, key, d).is_some_and(|t| !same(&t, &game_copy.text)))
            {
                changed.push((category.clone(), key.clone()));
            }
        }

        let mut old = Snapshot {
            version: "vold".into(),
            objects: BTreeMap::new(),
        };
        for (category, key) in report.defined.keys() {
            let Some(game_copy) = now.get(category, key) else { continue };
            let mut text = match game_copy.text.rfind('}') {
                Some(end) => format!("{} # old\n{}", &game_copy.text[..end], &game_copy.text[end..]),
                None => format!("{}\n# old", game_copy.text),
            };
            if changed.contains(&(category.clone(), key.clone())) {
                // A changed value: an extra assignment right after the first brace.
                text = match text.find('{') {
                    Some(open) => format!("{}\n\told_game_only = yes\n{}", &text[..=open], &text[open + 1..]),
                    None => format!("{text}\nold_game_only = yes"),
                };
            }
            old.objects.insert(
                id(category, key),
                Saved {
                    file: game_copy.file.clone(),
                    text,
                },
            );
        }

        let found = behind(&old, &now, &report.defined, &roots);
        println!("SIMULATED behind={}", found.len());
        for b in found.iter().take(5) {
            println!("  example: {} {} (mod #{} {})", b.category, b.key, b.mod_position, b.file);
        }
        for (category, key) in &changed {
            let listed = found.iter().any(|b| &b.category == category && &b.key == key);
            let definitions = &report.defined[&(category.clone(), key.clone())];
            let game_file = now.get(category, key).unwrap().file.clone();
            let why = if listed {
                "listed: a mod's copy is the one used and differs from the new game".to_owned()
            } else {
                let mut all = Vec::new();
                if !definitions.iter().any(|d| conflicts::vfs_paths_equal(&d.file, &game_file)) {
                    all.push(Definition {
                        mod_position: 0,
                        file: game_file.clone(),
                    });
                }
                all.extend(definitions.iter().map(|d| Definition {
                    mod_position: d.mod_position + 1,
                    file: d.file.clone(),
                }));
                let winner = ObjectConflict {
                    category: category.clone(),
                    key: key.clone(),
                    definitions: all,
                }
                .winner()
                .map(|(i, _)| i);
                match winner {
                    Some(0) if !definitions.iter().any(|d| d.file.eq_ignore_ascii_case(&game_file)) => {
                        format!("not listed: the game's own file {game_file} wins over the mods' copies")
                    }
                    _ => "not listed: the mod copy that is used already matches the new game (or couldn't be read)".to_owned(),
                }
            };
            println!("  changed {category} {key}: {why}");
        }
    }
}
