//! Updating a Windows install made from the zip. The running app can't
//! replace its own files, so the new version is unpacked beside, started with
//! `--finish-update <old pid> <install folder>`, waits for the old process
//! to exit, copies itself over the install and starts it again.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::platform::WINDOWS_EXE;

/// The argument that makes a started app finish an update instead of
/// opening its window.
pub const FINISH_FLAG: &str = "--finish-update";
/// How long the new version waits for the old one to quit.
const WAIT: Duration = Duration::from_secs(30);

/// Where the program sits in a bundle.
fn exe_in(root: &Path) -> PathBuf {
    root.join("bin").join(WINDOWS_EXE)
}

/// Unpacks the zip into `stage_dir` and returns the bundle inside it, the
/// folder holding `bin/DrukhalManager.exe`.
pub fn stage(zip: &Path, stage_dir: &Path) -> Result<PathBuf, String> {
    let _ = std::fs::remove_dir_all(stage_dir);
    std::fs::create_dir_all(stage_dir).map_err(|e| tf!("Could not unpack the update: {error}", error = e))?;
    crate::mods::archive::extract(zip, stage_dir).map_err(|e| tf!("Could not unpack the update: {error}", error = e))?;
    let nested = std::fs::read_dir(stage_dir)
        .map_err(|e| tf!("Could not unpack the update: {error}", error = e))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir());
    std::iter::once(stage_dir.to_path_buf())
        .chain(nested)
        .find(|root| exe_in(root).is_file())
        .ok_or_else(|| t!("The update doesn't contain DrukhalManager"))
}

/// Folders of the bundle the update replaces wholesale: a file of the old
/// version in one of them that the new one doesn't have is removed, as the
/// installer does. Everything else in the install is the user's.
const REPLACED_FOLDERS: [&str; 3] = ["bin", "lib", "share"];

/// Where the files an update overwrites are kept until it has succeeded:
/// beside the unpacked update.
fn backup_dir(staged: &Path) -> PathBuf {
    staged
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == "stage"))
        .and_then(Path::parent)
        .map_or_else(|| std::env::temp_dir().join("drukhal-update-backup"), |dir| dir.join("backup"))
}

/// Unpacks the zip and starts the new version from it to finish the update
/// of the install at `install` to `version`; the caller then quits.
pub fn begin(zip: &Path, install: &Path, version: &str) -> Result<(), String> {
    let stage_dir = zip.parent().ok_or_else(|| t!("The update has no folder"))?.join("stage");
    let staged = stage(zip, &stage_dir)?;
    super::pending::write(&super::pending::Pending {
        version: version.to_owned(),
        log: crate::diagnostics::dir().join("drukhal-manager.log").display().to_string(),
        error: None,
    })?;
    crate::diagnostics::log!("update", "Unpacked the update to {}; handing over to it", staged.display());
    let args = [
        OsString::from(FINISH_FLAG),
        OsString::from(std::process::id().to_string()),
        install.as_os_str().to_owned(),
    ];
    crate::platform::spawn_detached(&exe_in(&staged), &args).map_err(|e| tf!("Could not start the update: {error}", error = e))
}

/// Waits for process `pid` to exit.
#[cfg(windows)]
pub fn wait_for_exit(pid: u32, timeout: Duration) -> Result<(), String> {
    use std::ffi::c_void;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_TIMEOUT: u32 = 0x102;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    const WAIT_OBJECT_0: u32 = 0;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    // SAFETY: plain Win32 calls; the handle is only used between the two
    // calls that open and close it.
    let (handle, open_error) = unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, pid);
        (handle, std::io::Error::last_os_error().raw_os_error())
    };
    if handle.is_null() {
        // No such process: it is already gone. Any other refusal doesn't say
        // whether it is, so give it the whole time to quit.
        if open_error != Some(ERROR_INVALID_PARAMETER) {
            crate::diagnostics::log!("update", "Could not watch process {pid} ({open_error:?}); waiting {}s", timeout.as_secs());
            std::thread::sleep(timeout);
        }
        return Ok(());
    }
    // SAFETY: as above.
    let result = unsafe { WaitForSingleObject(handle, timeout.as_millis().min(u32::MAX as u128 - 1) as u32) };
    // SAFETY: as above.
    unsafe { CloseHandle(handle) };
    match result {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => Err(t!("DrukhalManager didn't quit in time")),
        // WAIT_FAILED or anything else: it can't be told whether it quit.
        _ => {
            crate::diagnostics::log!("update", "Waiting for process {pid} failed; waiting {}s", timeout.as_secs());
            std::thread::sleep(timeout);
            Ok(())
        }
    }
}

/// Waits for process `pid` to exit.
#[cfg(not(windows))]
pub fn wait_for_exit(pid: u32, timeout: Duration) -> Result<(), String> {
    let proc = PathBuf::from("/proc").join(pid.to_string());
    let start = std::time::Instant::now();
    while proc.exists() {
        if start.elapsed() >= timeout {
            return Err(t!("DrukhalManager didn't quit in time"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Copies the files of `staged` over the install at `install`, replacing
/// those that exist. The program itself goes last. Every file it overwrites
/// is first copied to `backup`; when a copy fails, the files already done
/// are put back as they were, so the install is the old version again.
/// Only once everything is copied are the old version's files that the new
/// one doesn't have removed, and only from `bin`, `lib` and `share`. Refuses
/// a folder that isn't a DrukhalManager install. Returns how many files were
/// copied and how many removed.
pub fn apply(staged: &Path, install: &Path, backup: &Path) -> Result<(usize, usize), String> {
    let same = matches!((staged.canonicalize(), install.canonicalize()), (Ok(a), Ok(b)) if a == b);
    if !exe_in(install).is_file() || same {
        return Err(tf!("{path} isn't a DrukhalManager install, so nothing was changed", path = install.display()));
    }
    let mut files = Vec::new();
    collect(staged, Path::new(""), &mut files).map_err(|e| tf!("Could not read the update: {error}", error = e))?;
    let exe = exe_in(Path::new(""));
    files.sort();
    files.sort_by_key(|f| *f == exe);
    let _ = std::fs::remove_dir_all(backup);

    let (mut replaced, mut created) = (Vec::new(), Vec::new());
    for relative in &files {
        let target = install.join(relative);
        let existed = target.is_file();
        let step = (|| {
            if existed {
                let saved = backup.join(relative);
                if let Some(parent) = saved.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(&target, saved)?;
            }
            replace(&staged.join(relative), &target)
        })();
        match step {
            Ok(()) if existed => replaced.push(relative),
            Ok(()) => created.push(relative),
            Err(e) => {
                for relative in replaced {
                    if let Err(e) = replace(&backup.join(relative), &install.join(relative)) {
                        crate::diagnostics::log!("update", "Could not put back {}: {e}", relative.display());
                    }
                }
                for relative in created {
                    let _ = std::fs::remove_file(install.join(relative));
                }
                return Err(tf!(
                    "Could not update {file}: {error}. The old version was put back",
                    file = relative.display(),
                    error = e
                ));
            }
        }
    }

    let mut old = Vec::new();
    for folder in REPLACED_FOLDERS {
        if install.join(folder).is_dir() {
            let _ = collect(install, Path::new(folder), &mut old);
        }
    }
    let removed = old
        .iter()
        .filter(|f| !files.contains(f) && std::fs::remove_file(install.join(f)).is_ok())
        .count();
    let _ = std::fs::remove_dir_all(backup);
    Ok((files.len(), removed))
}

fn collect(root: &Path, relative: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root.join(relative))? {
        let entry = entry?;
        let path = relative.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            collect(root, &path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

/// Copies `from` to `to` by way of a file beside it, so `to` is never left
/// half-written.
fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = to.with_file_name(format!(".{}.update", to.file_name().unwrap_or_default().to_string_lossy()));
    std::fs::copy(from, &temp)?;
    crate::platform::rename(&temp, to).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// Handles `--finish-update <pid> <install folder>` if that is what the app
/// was started with: `None` otherwise. The app's own folder is the staged
/// bundle. The installed version is started again either way, so a failed
/// update doesn't leave the user without the app.
pub fn finish_from_args(args: &[String]) -> Option<Result<(), String>> {
    if args.first().map(String::as_str) != Some(FINISH_FLAG) {
        return None;
    }
    let result = finish(args.get(1), args.get(2));
    match &result {
        Ok(()) => crate::diagnostics::log!("update", "Update finished"),
        Err(e) => crate::diagnostics::log!("update", "Update failed: {e}"),
    }
    Some(result)
}

fn finish(pid: Option<&String>, install: Option<&String>) -> Result<(), String> {
    let (Some(pid), Some(install)) = (pid.and_then(|p| p.parse::<u32>().ok()), install) else {
        return Err(t!("The update needs the old version's process and folder"));
    };
    let install = PathBuf::from(install);
    let result: Result<(), String> = (|| {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let staged = exe
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| t!("The update isn't in a bundle"))?
            .to_path_buf();
        crate::diagnostics::log!("update", "Waiting for process {pid} to quit");
        wait_for_exit(pid, WAIT)?;
        let (copied, removed) = apply(&staged, &install, &backup_dir(&staged))?;
        crate::diagnostics::log!(
            "update",
            "Replaced {copied} files in {} and removed {removed} it no longer has",
            install.display()
        );
        Ok(())
    })();
    if let Err(e) = &result {
        super::pending::record_error(e);
    }
    let relaunched = crate::platform::spawn_detached(&exe_in(&install), &[]).map_err(|e| tf!("Could not start DrukhalManager again: {error}", error = e));
    result.and(relaunched)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::archive::write_zip;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drukhal-portable-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn staging_finds_the_bundle_inside_the_zips_folder() {
        let dir = scratch("stage");
        let zip = dir.join("update.zip");
        write_zip(
            &zip,
            &[("DrukhalManager/bin/DrukhalManager.exe", "new"), ("DrukhalManager/share/locale/de.mo", "de")],
        );
        let staged = stage(&zip, &dir.join("stage")).unwrap();
        assert_eq!(staged, dir.join("stage/DrukhalManager"));
        assert_eq!(std::fs::read_to_string(staged.join("bin/DrukhalManager.exe")).unwrap(), "new");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn staging_refuses_a_zip_without_the_program() {
        let dir = scratch("no-exe");
        let zip = dir.join("update.zip");
        write_zip(&zip, &[("DrukhalManager/readme.txt", "hi")]);
        assert!(stage(&zip, &dir.join("stage")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn applying_replaces_bundle_files_and_keeps_the_users_others() {
        let dir = scratch("apply");
        let (staged, install) = (dir.join("staged"), dir.join("install"));
        write(&staged.join("bin/DrukhalManager.exe"), "new exe");
        write(&staged.join("bin/new.dll"), "new dll");
        write(&staged.join("share/locale/de/a.mo"), "de");
        write(&install.join("bin/DrukhalManager.exe"), "old exe");
        write(&install.join("bin/old.dll"), "old dll");
        write(&install.join("share/locale/de/gone.mo"), "old");
        write(&install.join("notes.txt"), "mine");
        write(&install.join("LICENSE"), "licence of the old bundle, not in a replaced folder");

        let (copied, removed) = apply(&staged, &install, &dir.join("backup")).unwrap();

        assert_eq!((copied, removed), (3, 2));
        assert_eq!(std::fs::read_to_string(install.join("bin/DrukhalManager.exe")).unwrap(), "new exe");
        assert_eq!(std::fs::read_to_string(install.join("bin/new.dll")).unwrap(), "new dll");
        assert_eq!(std::fs::read_to_string(install.join("share/locale/de/a.mo")).unwrap(), "de");
        assert!(!install.join("bin/old.dll").exists(), "a file of the old bundle the new one lacks is removed");
        assert!(!install.join("share/locale/de/gone.mo").exists());
        assert_eq!(std::fs::read_to_string(install.join("notes.txt")).unwrap(), "mine");
        assert!(install.join("LICENSE").exists());
        assert!(!install.join("bin/.DrukhalManager.exe.update").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failure_half_way_puts_the_old_version_back_and_removes_nothing() {
        let dir = scratch("rollback");
        let (staged, install) = (dir.join("staged"), dir.join("install"));
        write(&staged.join("bin/DrukhalManager.exe"), "new exe");
        write(&staged.join("bin/added.dll"), "added");
        write(&staged.join("bin/new.dll"), "new dll");
        // A folder where the update has a file: copying it over fails.
        write(&staged.join("share/a.mo"), "new mo");
        write(&install.join("bin/DrukhalManager.exe"), "old exe");
        write(&install.join("bin/new.dll"), "old dll");
        write(&install.join("bin/old.dll"), "old only");
        write(&install.join("share/a.mo/inside.txt"), "x");

        let result = apply(&staged, &install, &dir.join("backup"));

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(install.join("bin/new.dll")).unwrap(), "old dll");
        assert_eq!(std::fs::read_to_string(install.join("bin/DrukhalManager.exe")).unwrap(), "old exe");
        assert_eq!(std::fs::read_to_string(install.join("bin/old.dll")).unwrap(), "old only");
        assert!(!install.join("bin/added.dll").exists());
        assert!(!install.join("share/.a.mo.update").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_backup_sits_beside_the_unpacked_update() {
        assert_eq!(
            backup_dir(Path::new("/cache/updates/id/stage/DrukhalManager")),
            Path::new("/cache/updates/id/backup")
        );
        assert_eq!(backup_dir(Path::new("/cache/updates/id/stage")), Path::new("/cache/updates/id/backup"));
    }

    #[test]
    fn applying_refuses_a_folder_that_is_not_an_install() {
        let dir = scratch("refuse");
        let (staged, other) = (dir.join("staged"), dir.join("documents"));
        write(&staged.join("bin/DrukhalManager.exe"), "new");
        write(&other.join("thesis.txt"), "mine");
        assert!(apply(&staged, &other, &dir.join("backup")).is_err());
        assert!(!other.join("bin").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn waiting_for_a_process_that_is_gone_returns_at_once() {
        // Far above any pid the system hands out.
        assert!(wait_for_exit(u32::MAX - 7, Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn waiting_for_a_process_that_keeps_running_times_out() {
        assert!(wait_for_exit(std::process::id(), Duration::from_millis(200)).is_err());
    }

    #[test]
    fn other_arguments_are_not_an_update() {
        assert!(finish_from_args(&["--mode".into(), "conflicts".into()]).is_none());
        assert!(finish_from_args(&[]).is_none());
    }
}
