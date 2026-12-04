//! A collection shared together with the merged patch, as one zip, like
//! Irony Mod Manager's Export Whole Collection: `collection.json` holds the
//! load order and `patch/` the patch folder, merge records included.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;

use super::patch::{self, Target};
use super::snapshot;
use crate::mods::collections::{self, Shared};

const COLLECTION: &str = "collection.json";
const PATCH: &str = "patch/";
const IRONY_COLLECTION: &str = "exported.json";
const IRONY_MODS: &str = "irony_exported_mods";

/// Writes `shared` and, if there is one, its patch `target` in `user_dir`
/// to a zip at `path`. Returns how many patch files went in.
pub fn export(path: &Path, shared: &Shared, user_dir: &Path, target: &Target) -> io::Result<usize> {
    export_validated(path, shared, user_dir, target, None)
}

/// Like [`export`], also running the patch validation gate (and freshness
/// check when `roots` is `Some`) before packaging. Blocks export on any error.
pub fn export_validated(
    path: &Path,
    shared: &Shared,
    user_dir: &Path,
    target: &Target,
    roots: Option<&std::collections::HashMap<String, PathBuf>>,
) -> io::Result<usize> {
    export_zip(path, shared, user_dir, target, roots, BundleKind::Drukhal)
}

fn export_zip(
    path: &Path,
    shared: &Shared,
    user_dir: &Path,
    target: &Target,
    roots: Option<&std::collections::HashMap<String, PathBuf>>,
    kind: BundleKind,
) -> io::Result<usize> {
    let root = target.root(user_dir);
    if root.is_dir() {
        let report = patch::validate_dir(&root, roots)?;
        if let Some(summary) = report.packaging_error_summary() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Patch validation failed before packaging: {summary}"),
            ));
        }
    }
    let tmp = path.with_extension("zip.drukhal-tmp");
    let result = (|| {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&tmp)?);
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut files = Vec::new();
        if root.is_dir() {
            list(&root, &root, &mut files)?;
        }
        match kind {
            BundleKind::Drukhal => {
                zip.start_file(COLLECTION, options).map_err(io::Error::other)?;
                zip.write_all(&serde_json::to_vec_pretty(shared).map_err(io::Error::other)?)?;
            }
            BundleKind::Irony => {
                zip.start_file(IRONY_COLLECTION, options).map_err(io::Error::other)?;
                let json = collections::to_irony_collection_json(shared, !files.is_empty());
                zip.write_all(json.as_bytes())?;
            }
        }
        let prefix = match kind {
            BundleKind::Drukhal => PATCH,
            BundleKind::Irony => "",
        };
        for relative in &files {
            zip.start_file(format!("{prefix}{relative}"), options).map_err(io::Error::other)?;
            io::copy(&mut std::fs::File::open(root.join(relative))?, &mut zip)?;
        }
        zip.finish().map_err(io::Error::other)?.sync_all()?;
        crate::platform::rename(&tmp, path)?;
        Ok(files.len())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Every file under `dir`, relative to `root` with `/` separators.
fn list(root: &Path, dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            list(root, &path, out)?;
        } else if let Ok(relative) = path.strip_prefix(root) {
            out.push(crate::platform::game_path(relative));
        }
    }
    out.sort();
    Ok(())
}

/// Writes `shared` and, if there is one, its patch `target` in `user_dir`
/// as an Irony Mod Manager collection `.zip` (`exported.json` plus any patch
/// files at the archive root), importable via Irony's main Import button.
/// Returns how many patch files went in.
pub fn export_irony(path: &Path, shared: &Shared, user_dir: &Path, target: &Target) -> io::Result<usize> {
    export_irony_validated(path, shared, user_dir, target, None)
}

/// Like [`export_irony`], also running the patch validation gate (and freshness
/// check when `roots` is `Some`) before packaging. Blocks export on any error.
pub fn export_irony_validated(
    path: &Path,
    shared: &Shared,
    user_dir: &Path,
    target: &Target,
    roots: Option<&std::collections::HashMap<String, PathBuf>>,
) -> io::Result<usize> {
    export_zip(path, shared, user_dir, target, roots, BundleKind::Irony)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BundleKind {
    Drukhal,
    Irony,
}

/// A shared bundle, as read (either a DrukhalManager bundle or an Irony Mod
/// Manager collection `.zip`).
pub struct Bundle {
    pub path: PathBuf,
    pub collection: Shared,
    /// How many files its patch has; 0 if it has none.
    pub patch_files: usize,
    kind: BundleKind,
}

fn read_zip_text<R: io::Read + io::Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> io::Result<Option<String>> {
    let mut entry = match zip.by_name(name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(io::Error::other(e)),
    };
    let mut json = String::new();
    entry.read_to_string(&mut json)?;
    Ok(Some(json))
}

/// Reads the load order from the zip at `path`, if it is a DrukhalManager
/// bundle or an Irony Mod Manager collection archive.
pub fn read(path: &Path) -> io::Result<Bundle> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?).map_err(io::Error::other)?;
    if let Some(json) = read_zip_text(&mut zip, COLLECTION)? {
        let collection = serde_json::from_str(&json).map_err(io::Error::other)?;
        let patch_files = zip
            .file_names()
            .filter_map(Result::ok)
            .filter(|n| n.starts_with(PATCH) && !n.ends_with('/'))
            .count();
        return Ok(Bundle {
            path: path.to_owned(),
            collection,
            patch_files,
            kind: BundleKind::Drukhal,
        });
    }
    if let Some(json) = read_zip_text(&mut zip, IRONY_COLLECTION)? {
        let collection = collections::from_irony_json(&json).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a Stellaris Irony collection"))?;
        let has_descriptor = zip.file_names().filter_map(Result::ok).any(|n| n.eq_ignore_ascii_case("descriptor.mod"));
        let patch_files = if has_descriptor {
            zip.file_names()
                .filter_map(Result::ok)
                .filter(|n| !n.ends_with('/') && !is_irony_metadata(Path::new(n.as_ref())))
                .count()
        } else {
            0
        };
        return Ok(Bundle {
            path: path.to_owned(),
            collection,
            patch_files,
            kind: BundleKind::Irony,
        });
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "not a collection shared with its merged patch"))
}

fn is_irony_metadata(name: &Path) -> bool {
    let Some(first) = name.components().next() else {
        return true;
    };
    let s = first.as_os_str().to_string_lossy();
    s.eq_ignore_ascii_case(IRONY_COLLECTION) || s.eq_ignore_ascii_case(IRONY_MODS)
}

/// Makes the bundle's patch the patch `target` in `user_dir`, after backing
/// up what `target` held to `backup_dir`.
pub fn install_patch(bundle: &Bundle, user_dir: &Path, target: &Target, backup_dir: &Path) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&bundle.path)?).map_err(io::Error::other)?;
    crate::mods::archive::check_entries(zip.len())?;
    let staging = backup_dir.join(format!("imported-patch-{}.drukhal-tmp", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    let result = (|| {
        let mut total = 0;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(io::Error::other)?;
            if entry.is_dir() {
                continue;
            }
            // Entries with `..` or absolute paths would land outside it.
            let Some(name) = entry.enclosed_name() else { continue };
            let relative = match bundle.kind {
                BundleKind::Drukhal => {
                    let Ok(rel) = name.strip_prefix(PATCH.trim_end_matches('/')) else {
                        continue;
                    };
                    rel.to_path_buf()
                }
                BundleKind::Irony => {
                    if is_irony_metadata(&name) {
                        continue;
                    }
                    name
                }
            };
            if relative.as_os_str().is_empty() {
                continue;
            }
            let target = staging.join(relative);
            std::fs::create_dir_all(target.parent().unwrap())?;
            crate::mods::archive::copy_bounded(&mut entry, &mut std::fs::File::create(&target)?, &mut total)?;
        }
        if !staging.join("descriptor.mod").is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the shared patch has no descriptor"));
        }
        patch::check_manifest(&staging)?;
        snapshot::take(user_dir, target, backup_dir, snapshot::BEFORE_IMPORTING)?;
        snapshot::replace_patch(user_dir, target, &staging)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::patch;
    use crate::mods::collections::SharedMod;

    #[test]
    fn round_trips_with_the_patch() {
        let root = std::env::temp_dir().join(format!("drukhal-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (mine, theirs) = (root.join("mine"), root.join("theirs"));
        let patch = patch::test_target().root(&mine);
        std::fs::create_dir_all(patch.join("common/buildings")).unwrap();
        std::fs::write(patch.join("descriptor.mod"), "name=\"DrukhalManager Merged Patch\"\n").unwrap();
        std::fs::write(patch.join("common/buildings/zz_merged.txt"), "a = {}").unwrap();
        let shared = Shared {
            format: 1,
            name: "Main".into(),
            mods: vec![SharedMod {
                name: "A".into(),
                steam_id: Some(1),
                id: "mod/ugc_1.mod".into(),
                note: None,
            }],
        };
        let path = root.join("Main.zip");
        assert_eq!(export(&path, &shared, &mine, &patch::test_target()).unwrap(), 2);

        let bundle = read(&path).unwrap();
        assert_eq!((bundle.collection.name.as_str(), bundle.patch_files), ("Main", 2));
        // Their own patch is backed up and replaced.
        let theirs_patch = patch::test_target().root(&theirs);
        std::fs::create_dir_all(&theirs_patch).unwrap();
        std::fs::write(theirs_patch.join("descriptor.mod"), "name=\"old\"\n").unwrap();
        install_patch(&bundle, &theirs, &patch::test_target(), &root.join("backups")).unwrap();
        assert_eq!(std::fs::read_to_string(theirs_patch.join("common/buildings/zz_merged.txt")).unwrap(), "a = {}");
        assert!(std::fs::read_to_string(theirs.join(patch::test_target().id())).unwrap().contains("path="));
        let backups = snapshot::list(&root.join("backups"), &patch::test_target());
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].reason, snapshot::BEFORE_IMPORTING);

        std::fs::write(root.join("plain.zip"), b"PK").unwrap();
        assert!(read(&root.join("plain.zip")).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn refuses_a_bundle_whose_patch_manifest_leaves_its_folder() {
        let root = std::env::temp_dir().join(format!("drukhal-bundle-escape-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let user = root.join("user");
        let theirs_patch = patch::test_target().root(&user);
        std::fs::create_dir_all(&theirs_patch).unwrap();
        std::fs::write(theirs_patch.join("descriptor.mod"), "name=\"old\"\n").unwrap();
        let path = root.join("Bad.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let options = SimpleFileOptions::default();
        zip.start_file(COLLECTION, options).unwrap();
        zip.write_all(br#"{"format":1,"name":"Main","mods":[]}"#).unwrap();
        zip.start_file(format!("{PATCH}descriptor.mod"), options).unwrap();
        zip.write_all(b"name=\"evil\"\n").unwrap();
        zip.start_file(format!("{PATCH}drukhal_merges.json"), options).unwrap();
        zip.write_all(br#"{"merges":[{"category":"events","key":"k","script":"","sources":[],"file":"../../x.txt"}]}"#)
            .unwrap();
        zip.finish().unwrap();

        let bundle = read(&path).unwrap();
        let error = install_patch(&bundle, &user, &patch::test_target(), &root.join("backups")).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            std::fs::read_to_string(theirs_patch.join("descriptor.mod")).unwrap(),
            "name=\"old\"\n",
            "their patch is untouched"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn exports_and_imports_irony_collections() {
        let root = std::env::temp_dir().join(format!("drukhal-irony-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let shared = Shared {
            format: 1,
            name: "Irony Main".into(),
            mods: vec![
                SharedMod {
                    name: "Workshop".into(),
                    steam_id: Some(111),
                    id: "mod/ugc_111.mod".into(),
                    note: None,
                },
                SharedMod {
                    name: "Local".into(),
                    steam_id: None,
                    id: "mod/local.mod".into(),
                    note: None,
                },
            ],
        };
        let empty_user = root.join("empty_user");
        let path = root.join("IronyMain.zip");
        assert_eq!(export_irony(&path, &shared, &empty_user, &patch::test_target()).unwrap(), 0);

        let bundle = read(&path).unwrap();
        assert_eq!(bundle.collection, shared);
        assert_eq!(bundle.patch_files, 0);

        // Exporting with a merged patch places descriptor.mod and patch files at the zip root.
        let mine = root.join("mine");
        let mine_patch = patch::test_target().root(&mine);
        std::fs::create_dir_all(mine_patch.join("common/buildings")).unwrap();
        std::fs::write(mine_patch.join("descriptor.mod"), "name=\"DrukhalManager Merged Patch\"\n").unwrap();
        std::fs::write(mine_patch.join("common/buildings/zz_merged.txt"), "a = {}").unwrap();
        let exported_with_patch = root.join("IronyExportedWithPatch.zip");
        assert_eq!(export_irony(&exported_with_patch, &shared, &mine, &patch::test_target()).unwrap(), 2);

        let mut zip_reader = zip::ZipArchive::new(std::fs::File::open(&exported_with_patch).unwrap()).unwrap();
        let exported_json = read_zip_text(&mut zip_reader, IRONY_COLLECTION).unwrap().unwrap();
        assert!(exported_json.contains("\"PatchModEnabled\":true"));
        assert!(exported_json.contains("\"MergedFolderName\":null"));
        assert!(exported_json.contains("\"ModPaths\":null"));

        let bundle = read(&exported_with_patch).unwrap();
        assert_eq!(bundle.collection, shared);
        assert_eq!(bundle.patch_files, 2);

        // Single-source merges (picking one mod's version as-is) must not block packaging.
        let mut patch_state = patch::Patch::open(&mine, &patch::test_target()).unwrap();
        let eff_a = "pd_eff = {}";
        let eff_b = "pd_eff = { add_modifier = { modifier = m days = -1 } }";
        patch_state
            .save(
                &mine,
                None,
                "common/scripted_effects",
                "pd_eff",
                eff_b,
                vec![
                    patch::Print::new("mod/a.mod", "Mod A", "common/scripted_effects/a.txt", eff_a),
                    patch::Print::new("mod/b.mod", "Mod B", "common/scripted_effects/b.txt", eff_b),
                ],
            )
            .unwrap();
        assert!(!patch::validate_dir(&mine_patch, None).unwrap().redundant_merges.is_empty());
        assert!(export_irony_validated(&exported_with_patch, &shared, &mine, &patch::test_target(), None).is_ok());
        let theirs = root.join("theirs");
        install_patch(&bundle, &theirs, &patch::test_target(), &root.join("backups")).unwrap();
        assert_eq!(
            std::fs::read_to_string(patch::test_target().root(&theirs).join("common/buildings/zz_merged.txt")).unwrap(),
            "a = {}"
        );

        // An Irony zip that also carries a patch mod at its root.
        let with_patch = root.join("IronyWithPatch.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&with_patch).unwrap());
        let options = SimpleFileOptions::default();
        zip.start_file(IRONY_COLLECTION, options).unwrap();
        zip.write_all(collections::to_irony_collection_json(&shared, true).as_bytes()).unwrap();
        zip.start_file("descriptor.mod", options).unwrap();
        zip.write_all(b"name=\"Irony Patch\"\n").unwrap();
        zip.start_file("common/buildings/irony.txt", options).unwrap();
        zip.write_all(b"b = {}").unwrap();
        zip.start_file("irony_exported_mods/extra/ignored.txt", options).unwrap();
        zip.write_all(b"ignored").unwrap();
        zip.finish().unwrap();

        let bundle = read(&with_patch).unwrap();
        assert_eq!(bundle.patch_files, 2);
        let user = root.join("user");
        let target = patch::test_target();
        install_patch(&bundle, &user, &target, &root.join("backups")).unwrap();
        assert_eq!(
            std::fs::read_to_string(target.root(&user).join("common/buildings/irony.txt")).unwrap(),
            "b = {}"
        );
        assert!(!target.root(&user).join(IRONY_COLLECTION).exists());
        assert!(!target.root(&user).join(IRONY_MODS).exists());

        std::fs::remove_dir_all(&root).unwrap();
    }
}
