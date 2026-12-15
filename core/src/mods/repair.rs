//! Repairing mod descriptors: rewriting `path` entries that point at folders
//! that no longer exist (e.g. after moving a Steam library), and clearing out
//! descriptors whose mod is gone. Irony Mod Manager does the same kind of
//! cleanup (MIT, © 2020 Mario, https://github.com/bcssov/IronyModManager).
//! Every changed or removed file is copied to a backup folder first.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::Mod;
use crate::paradox::script::{self, Entry};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalePath {
    pub id: String,
    pub old: String,
    pub new: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Orphan {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Findings {
    pub stale: Vec<StalePath>,
    pub orphans: Vec<Orphan>,
}

impl Findings {
    pub fn is_empty(&self) -> bool {
        self.stale.is_empty() && self.orphans.is_empty()
    }
}

/// Descriptors in `<user_dir>/mod` whose `path` is wrong but whose files were
/// found elsewhere, and those whose files can't be found at all.
pub fn find(user_dir: &Path, mods: &[Mod]) -> Findings {
    let mut findings = Findings::default();
    for m in mods {
        if !user_dir.join(&m.id).is_file() {
            continue; // an enabled entry whose descriptor is already gone
        }
        let Some(old) = m.descriptor.path.as_deref() else { continue };
        let valid = crate::platform::resolve_game_descriptor_path(user_dir, old).is_some_and(|p| p.exists());
        match &m.content {
            Some(found) if !valid => {
                let new = crate::platform::descriptor_path_for(user_dir, found);
                if new != old {
                    findings.stale.push(StalePath {
                        id: m.id.clone(),
                        old: old.to_owned(),
                        new,
                    });
                }
            }
            None => findings.orphans.push(Orphan {
                id: m.id.clone(),
                name: if m.descriptor.name.is_empty() {
                    m.id.clone()
                } else {
                    m.descriptor.name.clone()
                },
            }),
            _ => {}
        }
    }
    findings
}

/// `src` with its top-level `path` (or `archive`) value replaced.
fn rewrite_path(src: &str, value: &str) -> Option<String> {
    let entries = script::parse_with_spans(src).ok()?;
    let (key, range) = entries
        .iter()
        .find_map(|(e, r)| match e {
            Entry::Assign { key, .. } if key == "path" => Some(("path", r.clone())),
            _ => None,
        })
        .or_else(|| {
            entries.iter().find_map(|(e, r)| match e {
                Entry::Assign { key, .. } if key == "archive" => Some(("archive", r.clone())),
                _ => None,
            })
        })?;
    Some(format!("{}{key}=\"{value}\"{}", &src[..range.start], &src[range.end..]))
}

/// A descriptor [`apply`] couldn't repair, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub id: String,
    pub error: String,
}

/// What [`apply`] did.
#[derive(Debug)]
pub struct Applied {
    /// The folder holding copies of what changed, for restoring it.
    pub backup: PathBuf,
    /// Descriptors left alone because they couldn't be read.
    pub skipped: Vec<Skipped>,
}

/// Applies the repairs and removals, backing every touched descriptor up to
/// a new folder in `backup_dir`. A descriptor that can't be read is skipped
/// and reported rather than stopping the rest.
pub fn apply(user_dir: &Path, backup_dir: &Path, stale: &[StalePath], remove: &[Orphan]) -> io::Result<Applied> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let backup = backup_dir.join(format!("descriptors-{stamp}"));
    std::fs::create_dir_all(&backup)?;
    let backup_of = |id: &str| backup.join(Path::new(id).file_name().unwrap());

    let mut skipped = Vec::new();
    for s in stale {
        let file = user_dir.join(&s.id);
        // `discover` reads descriptors lossily, so a non-UTF-8 one can be
        // listed here; leave it for the user instead of failing the rest.
        let src = match std::fs::read_to_string(&file) {
            Ok(src) => src,
            Err(e) => {
                skipped.push(Skipped {
                    id: s.id.clone(),
                    error: e.to_string(),
                });
                continue;
            }
        };
        let Some(fixed) = rewrite_path(&src, &s.new) else { continue };
        std::fs::write(backup_of(&s.id), &src)?;
        let tmp = file.with_extension("mod.drukhal-tmp");
        std::fs::write(&tmp, fixed)?;
        crate::platform::rename(&tmp, &file)?;
    }
    for o in remove {
        let file = user_dir.join(&o.id);
        // Moved, not deleted: the backup folder can restore it.
        if crate::platform::rename(&file, backup_of(&o.id)).is_err() {
            std::fs::copy(&file, backup_of(&o.id))?;
            std::fs::remove_file(&file)?;
        }
    }
    Ok(Applied { backup, skipped })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_a_descriptor_that_isnt_utf8_and_repairs_the_rest() {
        let root = std::env::temp_dir().join(format!("drukhal-repair-utf8-{}", std::process::id()));
        let (user, workshop) = (root.join("user"), root.join("workshop"));
        std::fs::create_dir_all(user.join("mod")).unwrap();
        std::fs::create_dir_all(workshop.join("42")).unwrap();
        let bad = [
            b"name=\"Bad ".as_slice(),
            &[0xff],
            b"\"\nremote_file_id=\"42\"\npath=\"/old/library/42\"\n".as_slice(),
        ]
        .concat();
        std::fs::write(user.join("mod/ugc_42.mod"), &bad).unwrap();

        let mods = crate::mods::discover(&user, std::slice::from_ref(&workshop)).unwrap();
        let findings = find(&user, &mods);
        assert_eq!(findings.stale.len(), 1, "discovery reads it lossily, so it's found");
        let applied = apply(&user, &root.join("backups"), &findings.stale, &[]).unwrap();
        assert_eq!(applied.skipped.len(), 1);
        assert_eq!(applied.skipped[0].id, "mod/ugc_42.mod");
        assert!(!applied.skipped[0].error.is_empty(), "the reason is kept");
        assert_eq!(std::fs::read(user.join("mod/ugc_42.mod")).unwrap(), bad, "left untouched");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_and_repairs_descriptors() {
        let root = std::env::temp_dir().join(format!("drukhal-repair-{}", std::process::id()));
        let (user, workshop) = (root.join("user"), root.join("workshop"));
        std::fs::create_dir_all(user.join("mod/local")).unwrap();
        std::fs::create_dir_all(workshop.join("42")).unwrap();
        let moved = "version=\"1\"\nname=\"Moved\"\npath=\"/old/library/42\"\nremote_file_id=\"42\"\n";
        std::fs::write(user.join("mod/ugc_42.mod"), moved).unwrap();
        std::fs::write(user.join("mod/local.mod"), "name=\"Fine\" path=\"mod/local\"").unwrap();
        std::fs::write(user.join("mod/gone.mod"), "name=\"Gone\" path=\"/nowhere\"").unwrap();

        let mods = crate::mods::discover(&user, std::slice::from_ref(&workshop)).unwrap();
        let findings = find(&user, &mods);
        assert_eq!(
            findings.stale,
            [StalePath {
                id: "mod/ugc_42.mod".into(),
                old: "/old/library/42".into(),
                new: crate::platform::descriptor_path(&workshop.join("42"))
            }]
        );
        assert_eq!(
            findings.orphans,
            [Orphan {
                id: "mod/gone.mod".into(),
                name: "Gone".into()
            }]
        );

        let backup = apply(&user, &root.join("backups"), &findings.stale, &findings.orphans).unwrap().backup;
        let fixed = std::fs::read_to_string(user.join("mod/ugc_42.mod")).unwrap();
        assert_eq!(
            fixed,
            format!(
                "version=\"1\"\nname=\"Moved\"\npath=\"{}\"\nremote_file_id=\"42\"\n",
                crate::platform::descriptor_path(&workshop.join("42"))
            )
        );
        assert!(!user.join("mod/gone.mod").exists());
        assert_eq!(std::fs::read_to_string(backup.join("ugc_42.mod")).unwrap(), moved);
        assert!(backup.join("gone.mod").is_file());
        assert!(find(&user, &crate::mods::discover(&user, &[workshop]).unwrap()).is_empty());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn proton_repair_keeps_wine_paths_and_fixes_linux_or_moved_paths() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("drukhal-repair-proton-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lib = root.join("SteamLibrary");
        let pfx = lib.join("steamapps/compatdata/281990/pfx");
        let user = pfx.join("drive_c/users/steamuser/Documents/Paradox Interactive/Stellaris");
        let workshop = lib.join("steamapps/workshop/content/281990");
        std::fs::create_dir_all(user.join("mod/local")).unwrap();
        std::fs::create_dir_all(user.join("mod/drukhal_patch_x")).unwrap();
        std::fs::create_dir_all(workshop.join("42")).unwrap();
        std::fs::create_dir_all(workshop.join("99")).unwrap();
        std::fs::create_dir_all(pfx.join("dosdevices")).unwrap();
        symlink("../drive_c", pfx.join("dosdevices/c:")).unwrap();
        symlink(&lib, pfx.join("dosdevices/s:")).unwrap();
        symlink("/", pfx.join("dosdevices/z:")).unwrap();

        std::fs::write(user.join("mod/local.mod"), "name=\"Local Rel\" path=\"mod/local\"").unwrap();
        std::fs::write(
            user.join("mod/local_win.mod"),
            "name=\"Local Win\" path=\"C:/Users/steamuser/Documents/Paradox Interactive/Stellaris/mod/local\"",
        )
        .unwrap();
        std::fs::write(
            user.join("mod/ugc_42.mod"),
            "name=\"Valid Workshop\" path=\"S:/steamapps/workshop/content/281990/42\" remote_file_id=\"42\"\n",
        )
        .unwrap();
        std::fs::write(
            user.join("mod/ugc_99.mod"),
            "name=\"Moved Workshop\" path=\"Z:/old/99\" remote_file_id=\"99\"\n",
        )
        .unwrap();
        let legacy_linux = user.join("mod/drukhal_patch_x");
        std::fs::write(
            user.join("mod/drukhal_patch_x.mod"),
            format!("name=\"Patch X\" path=\"{}\"\n", legacy_linux.display()),
        )
        .unwrap();
        std::fs::write(user.join("mod/gone.mod"), "name=\"Gone\" path=\"Z:/nowhere\"\n").unwrap();

        let mods = crate::mods::discover(&user, std::slice::from_ref(&workshop)).unwrap();
        let findings = find(&user, &mods);
        let stale_ids: Vec<&str> = findings.stale.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(stale_ids.len(), 2);
        assert!(stale_ids.contains(&"mod/ugc_99.mod"));
        assert!(stale_ids.contains(&"mod/drukhal_patch_x.mod"));
        assert_eq!(
            findings.stale.iter().find(|s| s.id == "mod/ugc_99.mod").unwrap().new,
            "S:/steamapps/workshop/content/281990/99"
        );
        assert_eq!(
            findings.stale.iter().find(|s| s.id == "mod/drukhal_patch_x.mod").unwrap().new,
            "mod/drukhal_patch_x"
        );
        assert_eq!(
            findings.orphans,
            [Orphan {
                id: "mod/gone.mod".into(),
                name: "Gone".into()
            }]
        );

        apply(&user, &root.join("backups"), &findings.stale, &findings.orphans).unwrap();
        assert_eq!(
            std::fs::read_to_string(user.join("mod/ugc_99.mod")).unwrap(),
            "name=\"Moved Workshop\" path=\"S:/steamapps/workshop/content/281990/99\" remote_file_id=\"99\"\n"
        );
        assert_eq!(
            std::fs::read_to_string(user.join("mod/drukhal_patch_x.mod")).unwrap(),
            "name=\"Patch X\" path=\"mod/drukhal_patch_x\"\n"
        );
        assert!(find(&user, &crate::mods::discover(&user, &[workshop]).unwrap()).is_empty());

        std::fs::remove_dir_all(&root).unwrap();
    }
}
