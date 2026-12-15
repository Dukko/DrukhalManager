//! Where things live on this system, and the few things done differently
//! per platform. Code outside the UI goes through here rather than through
//! glib, so it stays free of GTK.
//!
//! On Linux, inside a Flatpak sandbox the usual XDG directories point into
//! the app's private folder, so the game's data, the Steam libraries and
//! this app's own settings (shared with a native install) are found through
//! the host's directories instead, which Flatpak passes in as `HOST_XDG_*`
//! variables. Caches and the app's private data stay in the sandbox.
//!
//! On Windows, settings roam with the user (`%APPDATA%`); everything else
//! stays on this machine (`%LOCALAPPDATA%`).

use std::path::{Path, PathBuf};

const APP_DIR: &str = "DrukhalManager";

pub fn is_flatpak() -> bool {
    cfg!(target_os = "linux") && Path::new("/.flatpak-info").exists()
}

/// How this copy of the app was installed, which decides how it can update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    Flatpak,
    /// Installed by the Inno Setup installer.
    WindowsInstaller,
    /// Unpacked from the Windows zip.
    WindowsPortable,
    /// Under `/usr`, put there by a package manager; `package` is its name
    /// when the license folder it installed gives it away.
    LinuxPackage {
        package: Option<String>,
    },
    /// A build from source or a development run.
    Other,
}

impl InstallKind {
    /// A short English name, for diagnostics.
    pub fn name(&self) -> String {
        match self {
            InstallKind::Flatpak => "Flatpak".to_owned(),
            InstallKind::WindowsInstaller => "Windows installer".to_owned(),
            InstallKind::WindowsPortable => "Windows portable".to_owned(),
            InstallKind::LinuxPackage { package: Some(package) } => format!("Linux package {package}"),
            InstallKind::LinuxPackage { package: None } => "Linux package".to_owned(),
            InstallKind::Other => "built from source".to_owned(),
        }
    }
}

/// The Windows installer's uninstaller, in the folder it installs into.
const UNINSTALLER: &str = "unins000.exe";
/// The program inside a Windows bundle, in its `bin` folder.
pub const WINDOWS_EXE: &str = "DrukhalManager.exe";
/// The AUR package's name; its license folder is named for the package.
const PACKAGE_PREFIX: &str = "drukhal-manager";

/// How the running app was installed. Looked at once.
pub fn install_kind() -> InstallKind {
    static KIND: std::sync::OnceLock<InstallKind> = std::sync::OnceLock::new();
    KIND.get_or_init(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        classify(
            &exe,
            is_flatpak(),
            cfg!(windows),
            |p| p.exists(),
            || owning_package(Path::new("/usr/share/licenses")),
        )
    })
    .clone()
}

fn classify(exe: &Path, flatpak: bool, windows: bool, exists: impl Fn(&Path) -> bool, package: impl FnOnce() -> Option<String>) -> InstallKind {
    if flatpak {
        return InstallKind::Flatpak;
    }
    if windows {
        let in_bundle = exe.file_name().is_some_and(|n| n == WINDOWS_EXE) && exe.parent().and_then(Path::file_name).is_some_and(|n| n == "bin");
        let root = exe.parent().and_then(Path::parent);
        return match root {
            Some(root) if in_bundle && exists(&root.join(UNINSTALLER)) => InstallKind::WindowsInstaller,
            Some(_) if in_bundle => InstallKind::WindowsPortable,
            _ => InstallKind::Other,
        };
    }
    if exe.starts_with("/usr") && !exe.starts_with("/usr/local") {
        return InstallKind::LinuxPackage { package: package() };
    }
    InstallKind::Other
}

/// The name of the package that installed this app, from the folder it
/// keeps its license in under `licenses`. Reading one folder is cheap, where
/// asking the package manager would not be.
fn owning_package(licenses: &Path) -> Option<String> {
    std::fs::read_dir(licenses)
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            e.file_name().into_string().ok().filter(|name| {
                name.strip_prefix(PACKAGE_PREFIX).is_some_and(|rest| rest.is_empty() || rest.starts_with('-')) && e.path().join("NOTICE").is_file()
            })
        })
        .min()
}

/// The folder a Windows bundle is installed in: the one above `bin`.
pub fn windows_install_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.parent()?.parent().map(Path::to_path_buf)
}

/// The user's home folder.
pub fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_default()
}

#[cfg(unix)]
fn xdg_dir(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home_dir().join(fallback))
}

/// An XDG directory as seen outside the sandbox.
#[cfg(unix)]
fn host_xdg_dir(host_var: &str, var: &str, fallback: &str) -> PathBuf {
    if is_flatpak() { xdg_dir(host_var, fallback) } else { xdg_dir(var, fallback) }
}

#[cfg(windows)]
fn local_app_data() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| home_dir().join("AppData/Local"))
}

/// `~/.local/share` on the host: where the Paradox games keep their user
/// data on Linux.
#[cfg(unix)]
pub fn host_data_dir() -> PathBuf {
    host_xdg_dir("HOST_XDG_DATA_HOME", "XDG_DATA_HOME", ".local/share")
}

/// `~/.config` on the host.
#[cfg(unix)]
pub fn host_config_dir() -> PathBuf {
    host_xdg_dir("HOST_XDG_CONFIG_HOME", "XDG_CONFIG_HOME", ".config")
}

/// `~/.local/state` on the host.
#[cfg(unix)]
pub fn host_state_dir() -> PathBuf {
    host_xdg_dir("HOST_XDG_STATE_HOME", "XDG_STATE_HOME", ".local/state")
}

/// The app's settings folder, shared between a Flatpak and a native install.
pub fn config_dir() -> PathBuf {
    #[cfg(unix)]
    let base = host_config_dir();
    #[cfg(windows)]
    let base = dirs::config_dir().unwrap_or_else(|| home_dir().join("AppData/Roaming"));
    base.join(APP_DIR)
}

/// The app's data the user would want kept with a native install too:
/// backups, logs, collections.
pub fn data_dir() -> PathBuf {
    #[cfg(unix)]
    let base = host_data_dir();
    #[cfg(windows)]
    let base = local_app_data();
    base.join(APP_DIR)
}

/// The app's private data: inside the sandbox when there is one.
pub fn private_data_dir() -> PathBuf {
    #[cfg(unix)]
    let base = xdg_dir("XDG_DATA_HOME", ".local/share");
    #[cfg(windows)]
    let base = local_app_data();
    base.join(APP_DIR)
}

/// Caches that can be rebuilt: inside the sandbox when there is one.
pub fn cache_dir() -> PathBuf {
    #[cfg(unix)]
    return xdg_dir("XDG_CACHE_HOME", ".cache").join(APP_DIR);
    #[cfg(windows)]
    return local_app_data().join(APP_DIR).join("cache");
}

/// The Paradox games' user data folder: `~/.local/share/Paradox Interactive`
/// on Linux, `Documents\Paradox Interactive` on Windows (wherever Documents
/// was moved to, OneDrive included).
pub fn paradox_dir() -> PathBuf {
    #[cfg(unix)]
    let base = host_data_dir();
    #[cfg(windows)]
    let base = dirs::document_dir().unwrap_or_else(|| home_dir().join("Documents"));
    base.join("Paradox Interactive")
}

/// A folder as a descriptor's `path=` (or `archive=`) holds it. On Windows
/// that's with `/` separators, as the Paradox launcher writes them.
pub fn descriptor_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) { text.replace('\\', "/") } else { text.into_owned() }
}

/// A folder as a descriptor's `path=` (or `archive=`) holds it for the game
/// associated with `user_dir`.
///
/// Paths inside `<user_dir>/mod` use the portable relative `mod/...` form.
/// Paths outside it under a Wine/Proton prefix are mapped through
/// `dosdevices/` to `/` Windows drive paths (`S:/...`, `Z:/...`).
pub fn descriptor_path_for(user_dir: &Path, path: &Path) -> String {
    if let Some(rel) = mod_relative_path(user_dir, path) {
        return rel;
    }
    if let Some(prefix) = WinePrefix::from_user_dir(user_dir)
        && let Some(win) = prefix.to_windows_path(path, '/')
    {
        return win;
    }
    descriptor_path(path)
}

/// A mod folder as `launcher-v2.sqlite`'s `mods.dirPath` column stores it.
///
/// Under a Wine/Proton prefix on Unix, the Windows Paradox Launcher expects a
/// Windows path with `\` separators (e.g. `C:\users\steamuser\...`).
pub fn launcher_dir_path(user_dir: &Path, path: &Path) -> String {
    if let Some(prefix) = WinePrefix::from_user_dir(user_dir)
        && let Some(win) = prefix.to_windows_path(path, '\\')
    {
        return win;
    }
    let text = path.to_string_lossy();
    if cfg!(windows) { text.replace('/', "\\") } else { text.into_owned() }
}

/// Resolves a descriptor's `path=` / `archive=` string to a host filesystem
/// path for reading or managing the mod's files.
///
/// On Unix, Windows drive paths (`S:/...`, `C:\...`) are translated through
/// the Proton/Wine prefix's `dosdevices/` when `user_dir` is inside a prefix.
/// Bare Linux `/...` paths still resolve on the host so existing mods aren't
/// misclassified as missing/orphans before repair.
pub fn resolve_descriptor_path(user_dir: &Path, raw: &str) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        if split_windows_drive(raw).is_some() {
            return WinePrefix::from_user_dir(user_dir)?.to_host_path(raw);
        }
        if raw.starts_with('/') {
            return Some(PathBuf::from(raw));
        }
        if WinePrefix::from_user_dir(user_dir).is_some() {
            let parts: Vec<&str> = raw.split(['/', '\\']).filter(|s| !s.is_empty() && *s != ".").collect();
            return Some(resolve_under_base(user_dir, &parts));
        }
        Some(user_dir.join(raw))
    }
    #[cfg(not(unix))]
    {
        let p = Path::new(raw);
        Some(if p.is_absolute() { p.to_path_buf() } else { user_dir.join(p) })
    }
}

/// Resolves a descriptor's `path=` / `archive=` string as the game itself
/// (`stellaris` or `stellaris.exe` via Proton/Wine) will read it.
///
/// Unlike [`resolve_descriptor_path`], bare Linux `/...` paths return `None`
/// when `user_dir` is inside a Wine/Proton prefix (because the Windows binary
/// rejects them), and Windows drive paths return `None` on native Linux.
pub fn resolve_game_descriptor_path(user_dir: &Path, raw: &str) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        if let Some(prefix) = WinePrefix::from_user_dir(user_dir) {
            if split_windows_drive(raw).is_some() {
                return prefix.to_host_path(raw);
            }
            if raw.starts_with('/') {
                return None;
            }
            let parts: Vec<&str> = raw.split(['/', '\\']).filter(|s| !s.is_empty() && *s != ".").collect();
            Some(resolve_under_base(user_dir, &parts))
        } else {
            if split_windows_drive(raw).is_some() {
                return None;
            }
            if raw.starts_with('/') {
                Some(PathBuf::from(raw))
            } else {
                Some(user_dir.join(raw))
            }
        }
    }
    #[cfg(not(unix))]
    {
        resolve_descriptor_path(user_dir, raw)
    }
}

/// A Wine/Proton prefix (`pfx` or `WINEPREFIX`) discovered from a Stellaris
/// user directory, with its `dosdevices/` drive mappings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinePrefix {
    root: PathBuf,
    drives: Vec<(char, PathBuf)>,
}

impl WinePrefix {
    /// Detects the Wine/Proton prefix containing `user_dir`, if any.
    pub fn from_user_dir(user_dir: &Path) -> Option<Self> {
        #[cfg(not(unix))]
        {
            let _ = user_dir;
            None
        }
        #[cfg(unix)]
        {
            let find_prefix = |path: &Path| -> Option<PathBuf> {
                path.ancestors().find_map(|anc| {
                    (anc.file_name() == Some(std::ffi::OsStr::new("drive_c")))
                        .then(|| anc.parent())
                        .flatten()
                        .filter(|prefix| {
                            prefix.join("dosdevices").is_dir()
                                || prefix.join("system.reg").is_file()
                                || prefix.join("user.reg").is_file()
                                || prefix.file_name().is_some_and(|n| n == "pfx")
                        })
                        .map(Path::to_path_buf)
                })
            };
            let prefix = find_prefix(user_dir).or_else(|| std::fs::canonicalize(user_dir).ok().as_deref().and_then(find_prefix))?;
            Some(Self::open(prefix))
        }
    }

    #[cfg(unix)]
    fn open(root: PathBuf) -> Self {
        let dosdevices = root.join("dosdevices");
        let mut drives: Vec<(char, PathBuf)> = Vec::new();
        let mut has_c = false;
        if let Ok(entries) = std::fs::read_dir(&dosdevices) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let bytes = name.as_encoded_bytes();
                if bytes.len() == 2
                    && bytes[0].is_ascii_alphabetic()
                    && bytes[1] == b':'
                    && let Ok(target) = std::fs::read_link(entry.path())
                {
                    let letter = (bytes[0] as char).to_ascii_uppercase();
                    if letter == 'C' {
                        has_c = true;
                    }
                    let abs = if target.is_absolute() { target } else { dosdevices.join(target) };
                    drives.push((letter, canon_or_norm(&abs)));
                }
            }
        } else {
            drives.push(('C', canon_or_norm(&root.join("drive_c"))));
            drives.push(('Z', PathBuf::from("/")));
            has_c = true;
        }
        if !has_c {
            drives.push(('C', canon_or_norm(&root.join("drive_c"))));
        }
        drives.sort_by(|a, b| {
            b.1.components()
                .count()
                .cmp(&a.1.components().count())
                .then_with(|| b.1.as_os_str().len().cmp(&a.1.as_os_str().len()))
                .then_with(|| a.0.cmp(&b.0))
        });
        Self { root, drives }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Translates a host Linux path to a Windows drive path using `sep`
    /// (`'/'` for `.mod` descriptors, `'\\'` for `launcher-v2.sqlite`).
    pub fn to_windows_path(&self, host_path: &Path, sep: char) -> Option<String> {
        let normalized = canon_or_norm(host_path);
        for (letter, base) in &self.drives {
            if let Ok(rel) = normalized.strip_prefix(base) {
                let tail: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                let mut out = format!("{letter}:{sep}");
                out.push_str(&tail.join(&sep.to_string()));
                return Some(out);
            }
        }
        None
    }

    /// Translates a Windows drive path (`S:/...`, `C:\...`) back to a host path
    /// via this prefix's `dosdevices/` mappings, matching components
    /// case-insensitively on disk when exact casing does not exist.
    pub fn to_host_path(&self, windows_path: &str) -> Option<PathBuf> {
        let (drive, rest) = split_windows_drive(windows_path)?;
        let (_, base) = self.drives.iter().find(|(letter, _)| *letter == drive)?;
        let parts: Vec<&str> = rest.split(['/', '\\']).filter(|s| !s.is_empty() && *s != ".").collect();
        Some(resolve_under_base(base, &parts))
    }
}

fn mod_relative_path(user_dir: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(user_dir).ok().map(Path::to_path_buf).or_else(|| {
        let norm_user = canon_or_norm(user_dir);
        let norm_path = canon_or_norm(path);
        norm_path.strip_prefix(&norm_user).ok().map(Path::to_path_buf)
    })?;
    let mut comps = rel.components();
    let first = comps.next()?;
    if first.as_os_str() != "mod" || comps.next().is_none() {
        return None;
    }
    Some(game_path(&rel))
}

fn split_windows_drive(path: &str) -> Option<(char, &str)> {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = &path[2..];
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            return Some(((bytes[0] as char).to_ascii_uppercase(), rest));
        }
    }
    None
}

#[cfg_attr(not(unix), allow(dead_code))]
fn resolve_under_base(base: &Path, parts: &[&str]) -> PathBuf {
    let mut collapsed: Vec<&str> = Vec::with_capacity(parts.len());
    for &part in parts {
        if part == ".." {
            collapsed.pop();
        } else {
            collapsed.push(part);
        }
    }
    let mut direct = base.to_path_buf();
    for &part in &collapsed {
        direct.push(part);
    }
    if direct.exists() || collapsed.is_empty() {
        return direct;
    }
    // Wine paths are case-insensitive; fall back component-by-component on case-sensitive Unix FS.
    let mut cur = base.to_path_buf();
    for (idx, &part) in collapsed.iter().enumerate() {
        let exact = cur.join(part);
        if exact.exists() {
            cur = exact;
            continue;
        }
        let matched = std::fs::read_dir(&cur).ok().and_then(|entries| {
            entries
                .flatten()
                .find_map(|e| e.file_name().to_str().is_some_and(|n| n.eq_ignore_ascii_case(part)).then(|| e.path()))
        });
        match matched {
            Some(found) => cur = found,
            None => {
                for &rem in &collapsed[idx..] {
                    cur.push(rem);
                }
                return cur;
            }
        }
    }
    cur
}

fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                None | Some(Component::ParentDir | Component::CurDir) => out.push(comp),
            },
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => out.push(comp),
        }
    }
    out
}

fn canon_or_norm(path: &Path) -> PathBuf {
    let lex = lexical_normalize(path);
    if let Ok(canon) = std::fs::canonicalize(&lex) {
        return canon;
    }
    let mut cur = lex.as_path();
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    while let Some(name) = cur.file_name() {
        tail.push(name);
        let Some(parent) = cur.parent() else { break };
        if let Ok(mut canon) = std::fs::canonicalize(parent) {
            for part in tail.into_iter().rev() {
                canon.push(part);
            }
            return canon;
        }
        cur = parent;
    }
    lex
}

/// A path relative to a mod's or the game's folder as the game names
/// files, and as conflicts, patches and reports key them: `/`-separated on
/// every platform.
pub fn game_path(relative: &Path) -> String {
    relative.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// `std::fs::rename`, except that on Windows a rename refused because
/// something briefly has the file open is tried again for a moment. That
/// happens when an antivirus or the search indexer opens a file that was just
/// written.
pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> std::io::Result<()> {
    let (from, to) = (from.as_ref(), to.as_ref());
    #[cfg(windows)]
    {
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        for _ in 0..10 {
            match std::fs::rename(from, to) {
                Err(e) if matches!(e.raw_os_error(), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)) => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                result => return result,
            }
        }
    }
    std::fs::rename(from, to)
}

/// Where `program` is installed, found through `PATH`.
pub fn find_program(program: &str) -> Option<PathBuf> {
    let candidate = |dir: &Path| -> Option<PathBuf> {
        let path = dir.join(program);
        if path.is_file() {
            return Some(path);
        }
        // `code` is `code.cmd`, `meld` is `meld.exe`…
        #[cfg(windows)]
        for ext in std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into())
            .split(';')
            .filter(|e| !e.is_empty())
        {
            let path = dir.join(format!("{program}{ext}"));
            if path.is_file() {
                return Some(path);
            }
        }
        None
    };
    if program.contains(['/', std::path::MAIN_SEPARATOR]) {
        return candidate(Path::new(""));
    }
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| candidate(&dir))
}

/// The operating system's name, for diagnostics: the distribution from
/// os-release (the host's, in the Flatpak), or the Windows version.
pub fn os_name() -> String {
    #[cfg(unix)]
    {
        let files: &[&Path] = if is_flatpak() {
            &[Path::new("/run/host/os-release"), Path::new("/run/host/usr/lib/os-release")]
        } else {
            &[Path::new("/etc/os-release"), Path::new("/usr/lib/os-release")]
        };
        files
            .iter()
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .find_map(|text| {
                text.lines()
                    .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                    .map(|v| v.trim_matches('"').to_owned())
            })
            .unwrap_or_else(|| "unknown".to_owned())
    }
    #[cfg(windows)]
    {
        let Ok(key) = windows_registry::LOCAL_MACHINE.open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion") else {
            return "Windows".to_owned();
        };
        // `ProductName` still says Windows 10 on Windows 11; the build tells.
        let build = key.get_string("CurrentBuild").unwrap_or_default();
        let name = if build.parse::<u32>().is_ok_and(|b| b >= 22000) {
            "Windows 11"
        } else {
            "Windows 10"
        };
        match key.get_string("DisplayVersion") {
            Ok(version) => format!("{name} {version} (build {build})"),
            Err(_) => format!("{name} (build {build})"),
        }
    }
}

/// Opens a folder, file or URL (`steam://…`, `https://…`) with the
/// desktop's handler: `xdg-open` on Linux (in the Flatpak it goes through
/// the OpenURI portal), `explorer` on Windows.
pub fn open(target: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut command = std::process::Command::new("explorer");
    #[cfg(not(windows))]
    let mut command = std::process::Command::new("xdg-open");
    command
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Reaped on its own thread: xdg-open returns quickly, explorer may not.
    let mut child = command.spawn()?;
    std::thread::spawn(move || drop(child.wait()));
    Ok(())
}

/// Starts `program` so it goes on running when this app quits, in a process
/// group of its own (on Windows, also without a console). Its output is
/// dropped.
pub fn spawn_detached(program: &Path, args: &[std::ffi::OsString]) -> std::io::Result<()> {
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = command.spawn()?;
    std::thread::spawn(move || drop(child.wait()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_folders_are_named_for_the_app() {
        for dir in [config_dir(), data_dir(), private_data_dir()] {
            assert!(dir.ends_with(APP_DIR), "{}", dir.display());
        }
        assert!(cache_dir().components().any(|c| c.as_os_str() == APP_DIR));
        assert!(paradox_dir().ends_with("Paradox Interactive"));
    }

    #[test]
    fn a_bundle_with_an_uninstaller_is_the_installer_and_without_is_portable() {
        let exe = Path::new("C:/Users/me/AppData/Local/Programs/DrukhalManager/bin/DrukhalManager.exe");
        let installed = |p: &Path| p.ends_with("DrukhalManager/unins000.exe");
        assert_eq!(classify(exe, false, true, installed, || None), InstallKind::WindowsInstaller);
        assert_eq!(classify(exe, false, true, |_| false, || None), InstallKind::WindowsPortable);
    }

    #[test]
    fn a_windows_build_outside_a_bundle_is_other() {
        let exe = Path::new("C:/src/DrukhalManager/target/release/drukhal-manager.exe");
        assert_eq!(classify(exe, false, true, |_| true, || None), InstallKind::Other);
    }

    #[test]
    fn the_flatpak_wins_over_the_path() {
        assert_eq!(
            classify(Path::new("/app/bin/drukhal-manager"), true, false, |_| false, || None),
            InstallKind::Flatpak
        );
    }

    #[test]
    fn under_usr_is_a_package_but_usr_local_and_cargo_are_not() {
        let named = || Some("drukhal-manager-git".to_owned());
        assert_eq!(
            classify(Path::new("/usr/bin/drukhal-manager"), false, false, |_| false, named),
            InstallKind::LinuxPackage {
                package: Some("drukhal-manager-git".into())
            }
        );
        assert_eq!(
            classify(Path::new("/usr/local/bin/drukhal-manager"), false, false, |_| false, || None),
            InstallKind::Other
        );
        assert_eq!(
            classify(Path::new("/home/me/.cargo/bin/drukhal-manager"), false, false, |_| false, || None),
            InstallKind::Other
        );
    }

    #[test]
    fn the_package_is_named_by_its_license_folder() {
        let root = std::env::temp_dir().join(format!("drukhal-licenses-{}", std::process::id()));
        std::fs::create_dir_all(root.join("drukhal-manager-git")).unwrap();
        std::fs::write(root.join("drukhal-manager-git/NOTICE"), "x").unwrap();
        std::fs::create_dir_all(root.join("drukhal-manager-other")).unwrap();
        std::fs::create_dir_all(root.join("unrelated")).unwrap();
        assert_eq!(owning_package(&root), Some("drukhal-manager-git".to_owned()));
        assert_eq!(owning_package(&root.join("missing")), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn finds_programs_on_the_path() {
        #[cfg(unix)]
        assert!(find_program("sh").is_some());
        #[cfg(windows)]
        assert!(find_program("cmd").is_some());
        assert!(find_program("drukhal-no-such-program").is_none());
    }

    #[test]
    fn lexical_normalizes_dots_and_parents() {
        assert_eq!(lexical_normalize(Path::new("/a/b/dosdevices/../drive_c")), PathBuf::from("/a/b/drive_c"));
        assert_eq!(lexical_normalize(Path::new("/..")), PathBuf::from("/"));
        assert_eq!(lexical_normalize(Path::new("../../a")), PathBuf::from("../../a"));
        assert_eq!(lexical_normalize(Path::new("a/./b/../c")), PathBuf::from("a/c"));
    }

    #[cfg(unix)]
    #[test]
    fn proton_prefix_and_path_translation() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("drukhal-proton-platform-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lib = root.join("SteamLibrary");
        let lib2 = root.join("SteamLibrary2");
        let extra = root.join("Extra");
        let pfx = lib.join("steamapps/compatdata/281990/pfx");
        let drive_c = pfx.join("drive_c");
        let user_dir = drive_c.join("users/steamuser/Documents/Paradox Interactive/Stellaris");
        let patch_dir = user_dir.join("mod/drukhal_patch_main");
        let workshop_42 = lib.join("steamapps/workshop/content/281990/42");
        let outside_mod = lib2.join("mod_a");
        let dos = pfx.join("dosdevices");

        std::fs::create_dir_all(&patch_dir).unwrap();
        std::fs::create_dir_all(&workshop_42).unwrap();
        std::fs::create_dir_all(&outside_mod).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::create_dir_all(&dos).unwrap();
        symlink("../drive_c", dos.join("c:")).unwrap();
        symlink(&lib, dos.join("s:")).unwrap();
        symlink(&extra, dos.join("d:")).unwrap();
        // Noise entries that Wine puts in dosdevices/ must be ignored.
        symlink("/dev/null", dos.join("d::")).unwrap();
        symlink("/dev/null", dos.join("com1")).unwrap();
        symlink("/", dos.join("z:")).unwrap();

        let prefix = WinePrefix::from_user_dir(&user_dir).expect("detects Proton prefix");
        assert_eq!(prefix.root(), pfx.canonicalize().unwrap());

        assert_eq!(
            prefix.to_windows_path(&patch_dir, '/').as_deref(),
            Some("C:/users/steamuser/Documents/Paradox Interactive/Stellaris/mod/drukhal_patch_main")
        );
        assert_eq!(
            prefix.to_windows_path(&workshop_42, '/').as_deref(),
            Some("S:/steamapps/workshop/content/281990/42")
        );
        let outside_win = prefix.to_windows_path(&outside_mod, '/').unwrap();
        assert!(outside_win.starts_with("Z:/"), "sibling SteamLibrary2 must not match S: ({outside_win})");

        assert_eq!(
            prefix.to_host_path("S:/steamapps/workshop/content/281990/42").unwrap(),
            workshop_42.canonicalize().unwrap()
        );
        assert_eq!(
            prefix
                .to_host_path(r"C:\Users\SteamUser\Documents\Paradox Interactive\Stellaris\mod\drukhal_patch_main")
                .unwrap(),
            patch_dir.canonicalize().unwrap()
        );
        assert_eq!(prefix.to_host_path("C:relative"), None);
        assert_eq!(prefix.to_host_path("d::/foo"), None);

        assert_eq!(descriptor_path_for(&user_dir, &patch_dir), "mod/drukhal_patch_main");
        assert_eq!(descriptor_path_for(&user_dir, &workshop_42), "S:/steamapps/workshop/content/281990/42");
        assert_eq!(
            launcher_dir_path(&user_dir, &patch_dir),
            r"C:\users\steamuser\Documents\Paradox Interactive\Stellaris\mod\drukhal_patch_main"
        );
        assert_eq!(launcher_dir_path(&user_dir, &workshop_42), r"S:\steamapps\workshop\content\281990\42");

        assert_eq!(
            resolve_descriptor_path(&user_dir, "S:/steamapps/workshop/content/281990/42"),
            Some(workshop_42.canonicalize().unwrap())
        );
        assert_eq!(
            resolve_game_descriptor_path(&user_dir, "S:/steamapps/workshop/content/281990/42"),
            Some(workshop_42.canonicalize().unwrap())
        );
        assert_eq!(resolve_descriptor_path(&user_dir, &patch_dir.to_string_lossy()), Some(patch_dir.clone()));
        assert_eq!(
            resolve_game_descriptor_path(&user_dir, &patch_dir.to_string_lossy()),
            None,
            "bare Unix paths fail under Proton"
        );

        let native = root.join("native/Stellaris");
        std::fs::create_dir_all(&native).unwrap();
        assert_eq!(WinePrefix::from_user_dir(&native), None);
        assert_eq!(resolve_game_descriptor_path(&native, "S:/steamapps/workshop/content/281990/42"), None);

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn wine_prefix_with_system_reg_works_without_dosdevices() {
        let root = std::env::temp_dir().join(format!("drukhal-wine-reg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let wine = root.join("wine");
        let user_dir = wine.join("drive_c/users/steamuser/Documents/Paradox Interactive/Stellaris");
        let extra = root.join("other");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::write(wine.join("system.reg"), "").unwrap();

        let prefix = WinePrefix::from_user_dir(&user_dir).expect("detects Wine prefix via system.reg");
        assert_eq!(
            prefix.to_windows_path(&user_dir, '\\').as_deref(),
            Some(r"C:\users\steamuser\Documents\Paradox Interactive\Stellaris")
        );
        assert!(prefix.to_windows_path(&extra, '/').unwrap().starts_with("Z:/"));

        std::fs::remove_dir_all(&root).unwrap();
    }
}
