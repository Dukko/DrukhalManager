//! Deleting a local mod from the app: its descriptor and its folder or zip
//! in the game's user `mod` folder. Nothing is erased; both are moved into
//! a new folder in the backups folder, so a mistake can be undone by hand.
//!
//! Only paths inside `<user_dir>/mod` are ever touched.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::load_order::{self, DlcLoad};
use super::{Mod, Source, display_name, extra};
use crate::merge::patch;

/// What deleting a mod would remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The mod's descriptor path relative to the user dir, as the load order names it.
    pub id: String,
    /// The descriptor file, if it's there.
    pub descriptor: Option<PathBuf>,
    /// The mod's folder or zip, if it's there, inside the mod folder and
    /// used by no other mod.
    pub content: Option<PathBuf>,
    /// The mod's files and why they are left alone: they are outside the
    /// mod folder, or another mod uses them too.
    pub kept: Option<(PathBuf, String)>,
}

/// What [`remove`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removed {
    /// The folder in the backups folder holding what was moved; `None` when
    /// there was nothing to move.
    pub backup: Option<PathBuf>,
    /// Why the saved load order couldn't be updated, if it couldn't.
    pub load_order_error: Option<String>,
    /// A path that was copied to the backup but couldn't be fully removed.
    pub leftover: Option<PathBuf>,
}

/// Whether the app may offer to delete `m`: Workshop mods would only be
/// downloaded again, and the merged patches and the descriptors written for
/// the extra mod folder are managed by the app.
pub fn can_delete(m: &Mod) -> bool {
    let name = Path::new(&m.id)
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    m.source == Source::Local && !patch::is_patch(&m.id) && !name.starts_with("ugc_") && !name.starts_with(extra::PREFIX)
}

/// Works out what deleting `m` removes, given every mod `all`. A descriptor
/// or folder that's already gone is simply not listed. A descriptor that is
/// a link, or outside the mod folder, refuses the whole deletion. A folder
/// that is outside the mod folder, reaches out of it through a link, or is
/// used by another mod is left alone.
pub fn plan(user_dir: &Path, m: &Mod, all: &[Mod]) -> io::Result<Plan> {
    if !can_delete(m) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            tf!("{name} can't be deleted from here", name = display_name(m)),
        ));
    }
    let mod_dir = user_dir.join("mod");
    let descriptor = existing_descriptor(&mod_dir, &user_dir.join(&m.id))?;
    let (mut content, mut kept) = (None, None);
    if let Some(path) = &m.content {
        match existing(&mod_dir, path) {
            Ok(None) => {}
            Ok(Some(found)) => match shared_with(&found, &m.id, all) {
                Some(other) => kept = Some((found, tf!("{name} uses it too", name = other))),
                None => content = Some(found),
            },
            Err(_) => kept = Some((path.clone(), t!("it is outside the mod folder"))),
        }
    }
    Ok(Plan {
        id: m.id.clone(),
        descriptor,
        content,
        kept,
    })
}

/// Moves what `plan` lists into a new folder in `backup_dir`, and takes the
/// mod out of the saved load order, which would otherwise list it as a
/// missing mod. The plan is checked again first, since files may have
/// changed since it was made. An error means nothing was changed; a
/// problem after the files moved is in the [`Removed`].
pub fn remove(user_dir: &Path, backup_dir: &Path, plan: &Plan, all: &[Mod]) -> Result<Removed, String> {
    let mod_dir = user_dir.join("mod");
    let descriptor = match &plan.descriptor {
        Some(path) => existing_descriptor(&mod_dir, path).map_err(|e| e.to_string())?,
        None => None,
    };
    let content = match &plan.content {
        Some(path) => existing(&mod_dir, path)
            .map_err(|e| e.to_string())?
            .filter(|found| shared_with(found, &plan.id, all).is_none()),
        None => None,
    };
    let mut removed = Removed::default();
    if descriptor.is_some() || content.is_some() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let dir = new_backup_dir(backup_dir, stamp).map_err(|e| e.to_string())?;
        move_into(&dir, descriptor.as_deref(), content.as_deref(), &mut removed)?;
        removed.backup = Some(dir);
    }
    if let Err(e) = forget(user_dir, backup_dir, &plan.id) {
        removed.load_order_error = Some(e.to_string());
    }
    Ok(removed)
}

/// Checks that `path` is inside `mod_dir`, with links and `..` resolved,
/// and is not `mod_dir` itself.
pub fn inside(mod_dir: &Path, path: &Path) -> io::Result<()> {
    let root = std::fs::canonicalize(mod_dir)?;
    let found = std::fs::canonicalize(path)?;
    if found != root && found.starts_with(&root) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            tf!("{path} is not inside the mod folder", path = path.display()),
        ))
    }
}

fn existing(mod_dir: &Path, path: &Path) -> io::Result<Option<PathBuf>> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        Ok(_) => inside(mod_dir, path).map(|()| Some(path.to_owned())),
    }
}

/// A descriptor is a plain file; a link (even a broken one) is the user's
/// to deal with.
fn existing_descriptor(mod_dir: &Path, path: &Path) -> io::Result<Option<PathBuf>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            tf!("{path} is a link, not a descriptor file, so it isn't deleted from here", path = path.display()),
        )),
        _ => existing(mod_dir, path),
    }
}

/// The name of another mod whose files are `content`, inside it, or hold it.
fn shared_with(content: &Path, id: &str, all: &[Mod]) -> Option<String> {
    let mine = std::fs::canonicalize(content).ok()?;
    all.iter()
        .filter(|other| other.id != id)
        .find(|other| {
            other
                .content
                .as_deref()
                .and_then(|c| std::fs::canonicalize(c).ok())
                .is_some_and(|theirs| theirs.starts_with(&mine) || mine.starts_with(&theirs))
        })
        .map(|other| display_name(other).to_owned())
}

/// A new, empty folder in `backup_dir`, named for `stamp`.
fn new_backup_dir(backup_dir: &Path, stamp: u128) -> io::Result<PathBuf> {
    std::fs::create_dir_all(backup_dir)?;
    for attempt in 1.. {
        let name = if attempt == 1 {
            format!("removed-mod-{stamp}")
        } else {
            format!("removed-mod-{stamp}-{attempt}")
        };
        let dir = backup_dir.join(name);
        match std::fs::create_dir(&dir) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            result => return result.map(|()| dir),
        }
    }
    unreachable!()
}

fn file_name(path: &Path) -> &std::ffi::OsStr {
    path.file_name().unwrap_or_default()
}

/// Moves the descriptor and content into `dir`, leaving the originals
/// untouched when it fails.
fn move_into(dir: &Path, descriptor: Option<&Path>, content: Option<&Path>, removed: &mut Removed) -> Result<(), String> {
    let mut origins = Vec::new();
    if let Some(file) = descriptor {
        origins.push(format!("{} <- {}", file_name(file).to_string_lossy(), file.display()));
    }
    if let Some(path) = content {
        origins.push(format!("content/{} <- {}", file_name(path).to_string_lossy(), path.display()));
    }
    if let Err(e) = std::fs::write(dir.join("where-from.txt"), origins.join("\n") + "\n") {
        let _ = std::fs::remove_dir_all(dir);
        return Err(e.to_string());
    }
    if let Some(file) = descriptor {
        match move_path(file, &dir.join(file_name(file))) {
            Ok(Moved::Whole) => {}
            Ok(Moved::Copied) => removed.leftover = Some(file.to_owned()),
            Err(e) => return Err(abandon(dir, None, e)),
        }
    }
    if let Some(path) = content {
        let target = dir.join("content").join(file_name(path));
        let moved = std::fs::create_dir_all(dir.join("content")).and_then(|()| move_path(path, &target));
        match moved {
            Ok(Moved::Whole) => {}
            Ok(Moved::Copied) => removed.leftover = Some(path.to_owned()),
            Err(e) => {
                // A descriptor that was only copied is still in place.
                let moved_descriptor = descriptor.filter(|_| removed.leftover.is_none());
                return Err(abandon(dir, moved_descriptor, e));
            }
        }
    }
    Ok(())
}

/// Puts a moved descriptor back and removes the backup folder, then says
/// what went wrong. If the descriptor can't be put back, the folder stays
/// and the message says where it is.
fn abandon(dir: &Path, moved_descriptor: Option<&Path>, error: io::Error) -> String {
    if let Some(file) = moved_descriptor
        && let Err(restore) = move_path(&dir.join(file_name(file)), file)
    {
        return tf!(
            "{error}. The descriptor could not be put back; it is in {folder}: {restore}",
            error = error,
            folder = dir.display(),
            restore = restore
        );
    }
    let _ = std::fs::remove_dir_all(dir);
    error.to_string()
}

enum Moved {
    Whole,
    /// Copied, but the original couldn't be fully removed.
    Copied,
}

/// Whether a failed rename was because the paths are on different drives,
/// the one failure a copy can get around.
fn crosses_devices(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::CrossesDevices
}

/// Renames, or where the backups are on another drive, copies and then
/// deletes. Any other failure (a locked file, no permission) leaves the
/// original alone. Links inside a folder are not followed, and are not
/// kept by a copy.
fn move_path(from: &Path, to: &Path) -> io::Result<Moved> {
    match crate::platform::rename(from, to) {
        Ok(()) => return Ok(Moved::Whole),
        Err(e) if !crosses_devices(&e) => return Err(e),
        Err(_) => {}
    }
    let is_dir = std::fs::symlink_metadata(from)?.is_dir();
    let copied = if is_dir { copy_dir(from, to) } else { std::fs::copy(from, to).map(drop) };
    if let Err(e) = copied {
        let _ = if is_dir { std::fs::remove_dir_all(to) } else { std::fs::remove_file(to) };
        return Err(e);
    }
    let gone = if is_dir { std::fs::remove_dir_all(from) } else { std::fs::remove_file(from) };
    Ok(if gone.is_ok() { Moved::Whole } else { Moved::Copied })
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Drops `id` from the saved load order, backing it up like any save.
fn forget(user_dir: &Path, backup_dir: &Path, id: &str) -> io::Result<()> {
    let load = DlcLoad::read(user_dir)?;
    if !load.enabled_mods.iter().any(|m| m == id) {
        return Ok(());
    }
    let rest: Vec<String> = load.enabled_mods.into_iter().filter(|m| m != id).collect();
    load_order::save(user_dir, backup_dir, &rest).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::Descriptor;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("drukhal-remove-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("user/mod")).unwrap();
        root
    }

    fn local(id: &str, content: Option<PathBuf>) -> Mod {
        Mod {
            id: id.into(),
            descriptor: Descriptor {
                name: id.into(),
                ..Default::default()
            },
            content,
            source: Source::Local,
            load_position: None,
            error: None,
            steam: None,
            requires: Vec::new(),
        }
    }

    #[test]
    fn paths_inside_the_mod_folder_are_accepted() {
        let root = scratch("inside");
        let mod_dir = root.join("user/mod");
        std::fs::create_dir_all(mod_dir.join("a/common")).unwrap();
        std::fs::write(mod_dir.join("a.mod"), "").unwrap();

        assert!(inside(&mod_dir, &mod_dir.join("a")).is_ok());
        assert!(inside(&mod_dir, &mod_dir.join("a.mod")).is_ok());
        assert!(inside(&mod_dir, &mod_dir.join("a/common")).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paths_outside_the_mod_folder_and_the_folder_itself_are_refused() {
        let root = scratch("outside");
        let mod_dir = root.join("user/mod");
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        std::fs::write(root.join("user/dlc_load.json"), "{}").unwrap();

        assert!(inside(&mod_dir, &mod_dir).is_err(), "the mod folder itself");
        assert!(inside(&mod_dir, &mod_dir.join("..")).is_err(), "its parent");
        assert!(inside(&mod_dir, &mod_dir.join("../dlc_load.json")).is_err(), "a file beside it");
        assert!(inside(&mod_dir, &mod_dir.join("../../elsewhere")).is_err(), "a folder elsewhere");
        assert!(inside(&mod_dir, &root.join("elsewhere")).is_err(), "an absolute path elsewhere");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_pointing_out_of_the_mod_folder_is_refused() {
        let root = scratch("link");
        let mod_dir = root.join("user/mod");
        std::fs::create_dir_all(root.join("precious")).unwrap();
        std::fs::write(root.join("precious/file.txt"), "keep").unwrap();
        std::os::unix::fs::symlink(root.join("precious"), mod_dir.join("sneaky")).unwrap();

        assert!(inside(&mod_dir, &mod_dir.join("sneaky")).is_err());
        assert!(inside(&mod_dir, &mod_dir.join("sneaky/file.txt")).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_descriptor_that_is_a_link_is_refused_even_when_broken() {
        let root = scratch("descriptor-link");
        let user = root.join("user");
        std::fs::write(user.join("mod/real.mod"), "name=\"Real\"\n").unwrap();
        std::os::unix::fs::symlink(user.join("mod/real.mod"), user.join("mod/linked.mod")).unwrap();
        std::os::unix::fs::symlink(user.join("mod/nowhere.mod"), user.join("mod/dangling.mod")).unwrap();

        for id in ["mod/linked.mod", "mod/dangling.mod"] {
            let m = local(id, None);
            let error = plan(&user, &m, std::slice::from_ref(&m)).unwrap_err();
            assert!(error.to_string().contains("is a link"), "{error}");
        }
        assert!(user.join("mod/real.mod").is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deleting_moves_the_descriptor_and_folder_to_the_backups_and_out_of_the_load_order() {
        let root = scratch("delete");
        let (user, backups) = (root.join("user"), root.join("backups"));
        std::fs::create_dir_all(user.join("mod/merged/common")).unwrap();
        std::fs::write(user.join("mod/merged/common/a.txt"), "x = 1").unwrap();
        std::fs::write(user.join("mod/merged.mod"), "name=\"Merged\"\npath=\"mod/merged\"\n").unwrap();
        std::fs::write(
            user.join("dlc_load.json"),
            r#"{"enabled_mods":["mod/a.mod","mod/merged.mod"],"disabled_dlcs":[]}"#,
        )
        .unwrap();
        let all = [local("mod/merged.mod", Some(user.join("mod/merged")))];

        let plan = plan(&user, &all[0], &all).unwrap();
        let backup = remove(&user, &backups, &plan, &all).unwrap().backup.unwrap();

        assert!(!user.join("mod/merged.mod").exists() && !user.join("mod/merged").exists());
        assert_eq!(std::fs::read_to_string(backup.join("content/merged/common/a.txt")).unwrap(), "x = 1");
        assert!(backup.join("merged.mod").is_file());
        assert!(std::fs::read_to_string(backup.join("where-from.txt")).unwrap().contains("merged.mod"));
        assert_eq!(DlcLoad::read(&user).unwrap().enabled_mods, ["mod/a.mod"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deleting_a_mod_whose_descriptor_is_missing_removes_its_folder_and_load_order_entry() {
        let root = scratch("no-descriptor");
        let (user, backups) = (root.join("user"), root.join("backups"));
        std::fs::create_dir_all(user.join("mod/orphan")).unwrap();
        std::fs::write(user.join("mod/orphan/file.txt"), "x").unwrap();
        std::fs::write(user.join("dlc_load.json"), r#"{"enabled_mods":["mod/orphan.mod"],"disabled_dlcs":[]}"#).unwrap();
        let all = [local("mod/orphan.mod", Some(user.join("mod/orphan")))];

        let plan = plan(&user, &all[0], &all).unwrap();
        assert_eq!(plan.descriptor, None);
        remove(&user, &backups, &plan, &all).unwrap();

        assert!(!user.join("mod/orphan").exists());
        assert!(DlcLoad::read(&user).unwrap().enabled_mods.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deleting_a_mod_with_neither_descriptor_nor_folder_only_clears_the_load_order() {
        let root = scratch("phantom");
        let (user, backups) = (root.join("user"), root.join("backups"));
        std::fs::write(
            user.join("dlc_load.json"),
            r#"{"enabled_mods":["mod/(Merged)_Multimerger_4.5.mod"],"disabled_dlcs":[]}"#,
        )
        .unwrap();
        let all = [local("mod/(Merged)_Multimerger_4.5.mod", None)];

        let plan = plan(&user, &all[0], &all).unwrap();
        let removed = remove(&user, &backups, &plan, &all).unwrap();

        assert_eq!(removed, Removed::default());
        assert!(DlcLoad::read(&user).unwrap().enabled_mods.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deleting_a_mod_whose_folder_is_missing_removes_just_the_descriptor() {
        let root = scratch("no-folder");
        let (user, backups) = (root.join("user"), root.join("backups"));
        std::fs::write(user.join("mod/hollow.mod"), "name=\"Hollow\"\npath=\"mod/hollow\"\n").unwrap();
        let all = [local("mod/hollow.mod", Some(user.join("mod/hollow")))];

        let plan = plan(&user, &all[0], &all).unwrap();
        assert_eq!(plan.content, None);
        remove(&user, &backups, &plan, &all).unwrap();

        assert!(!user.join("mod/hollow.mod").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_folder_outside_the_mod_folder_is_left_alone() {
        let root = scratch("kept");
        let (user, backups) = (root.join("user"), root.join("backups"));
        std::fs::create_dir_all(root.join("external/mod")).unwrap();
        std::fs::write(user.join("mod/ext.mod"), "name=\"Ext\"\n").unwrap();
        let all = [local("mod/ext.mod", Some(root.join("external/mod")))];

        let plan = plan(&user, &all[0], &all).unwrap();
        remove(&user, &backups, &plan, &all).unwrap();

        assert_eq!(plan.kept.map(|(path, _)| path), Some(root.join("external/mod")));
        assert!(root.join("external/mod").is_dir());
        assert!(!user.join("mod/ext.mod").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_folder_another_mod_uses_is_left_alone_when_it_is_the_same_or_nested() {
        let root = scratch("shared");
        let (user, backups) = (root.join("user"), root.join("backups"));
        std::fs::create_dir_all(user.join("mod/shared/inner")).unwrap();
        std::fs::write(user.join("mod/shared/inner/f.txt"), "x").unwrap();
        for id in ["a", "b", "outer", "inner"] {
            std::fs::write(user.join(format!("mod/{id}.mod")), "name=\"x\"\n").unwrap();
        }
        let all = [
            local("mod/a.mod", Some(user.join("mod/shared"))),
            local("mod/b.mod", Some(user.join("mod/shared"))),
            local("mod/outer.mod", Some(user.join("mod/shared"))),
            local("mod/inner.mod", Some(user.join("mod/shared/inner"))),
        ];

        for (i, other) in [(0, "mod/b.mod"), (2, "mod/a.mod"), (3, "mod/a.mod")] {
            let plan = plan(&user, &all[i], &all).unwrap();
            assert_eq!(plan.content, None, "{}", all[i].id);
            let reason = plan.kept.unwrap().1;
            assert!(reason.contains(other), "{reason}");
        }

        let stale = Plan {
            id: "mod/a.mod".into(),
            descriptor: Some(user.join("mod/a.mod")),
            content: Some(user.join("mod/shared")),
            kept: None,
        };
        remove(&user, &backups, &stale, &all).unwrap();

        assert!(
            user.join("mod/shared/inner/f.txt").is_file(),
            "a plan made before the other mod appeared doesn't move its files"
        );
        assert!(!user.join("mod/a.mod").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn files_that_vanished_since_the_plan_are_skipped() {
        let root = scratch("stale");
        let (user, backups) = (root.join("user"), root.join("backups"));
        std::fs::create_dir_all(user.join("mod/gone")).unwrap();
        std::fs::write(user.join("mod/gone.mod"), "name=\"Gone\"\n").unwrap();
        std::fs::write(user.join("dlc_load.json"), r#"{"enabled_mods":["mod/gone.mod"],"disabled_dlcs":[]}"#).unwrap();
        let all = [local("mod/gone.mod", Some(user.join("mod/gone")))];
        let plan = plan(&user, &all[0], &all).unwrap();
        std::fs::remove_dir_all(user.join("mod/gone")).unwrap();
        std::fs::remove_file(user.join("mod/gone.mod")).unwrap();

        let removed = remove(&user, &backups, &plan, &all).unwrap();

        assert_eq!(removed, Removed::default());
        assert!(DlcLoad::read(&user).unwrap().enabled_mods.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_load_order_that_cannot_be_updated_still_leaves_the_files_in_the_backup() {
        let root = scratch("forget-fails");
        let (user, backups) = (root.join("user"), root.join("backups"));
        std::fs::create_dir_all(user.join("mod/m")).unwrap();
        std::fs::write(user.join("mod/m.mod"), "name=\"M\"\n").unwrap();
        std::fs::write(user.join("dlc_load.json"), "{ not json").unwrap();
        let all = [local("mod/m.mod", Some(user.join("mod/m")))];

        let plan = plan(&user, &all[0], &all).unwrap();
        let removed = remove(&user, &backups, &plan, &all).unwrap();

        let backup = removed.backup.unwrap();
        assert!(backup.join("m.mod").is_file() && backup.join("content/m").is_dir());
        assert!(!user.join("mod/m.mod").exists() && !user.join("mod/m").exists());
        assert!(removed.load_order_error.is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn backup_folders_never_collide() {
        let root = scratch("collide");
        let backups = root.join("backups");

        let first = new_backup_dir(&backups, 5).unwrap();
        let second = new_backup_dir(&backups, 5).unwrap();
        let third = new_backup_dir(&backups, 5).unwrap();

        assert_eq!(first, backups.join("removed-mod-5"));
        assert_eq!(second, backups.join("removed-mod-5-2"));
        assert_eq!(third, backups.join("removed-mod-5-3"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_a_different_drive_falls_back_to_copying() {
        assert!(crosses_devices(&io::Error::from(io::ErrorKind::CrossesDevices)));
        assert!(!crosses_devices(&io::Error::from(io::ErrorKind::PermissionDenied)));
        assert!(!crosses_devices(&io::Error::from(io::ErrorKind::ResourceBusy)));
        assert!(!crosses_devices(&io::Error::from(io::ErrorKind::NotFound)));
    }

    #[test]
    fn workshop_mods_and_the_apps_own_descriptors_cannot_be_deleted() {
        let mut workshop = local("mod/ugc_5.mod", None);
        workshop.source = Source::Workshop;
        let phantom_workshop = local("mod/ugc_5.mod", None);
        let patch = local("mod/drukhal_merged_patch.mod", None);
        let linked = local("mod/drukhal_extra_thing.mod", None);

        assert!(![&workshop, &phantom_workshop, &patch, &linked].into_iter().any(can_delete));
        assert!(can_delete(&local("mod/mine.mod", None)));
    }
}
