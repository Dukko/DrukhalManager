//! Locating Steam libraries and Stellaris workshop content.
//!
//! The lookup order (on Linux native Steam, then Flatpak; on Windows where
//! the registry says Steam is; then every library listed in
//! `libraryfolders.vdf`) follows Irony Mod Manager's `SteamDirectory`
//! (MIT, © 2020 Mario, https://github.com/bcssov/IronyModManager).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

pub const STELLARIS_APP_ID: u32 = 281990;

#[cfg(unix)]
const ROOTS: &[&str] = &[
    ".local/share/Steam",
    ".steam/steam",
    ".steam/root",
    ".var/app/com.valvesoftware.Steam/.local/share/Steam",
    ".var/app/com.valvesoftware.Steam/data/Steam",
];

/// Candidate Steam install roots, most common first.
#[cfg(unix)]
fn steam_roots(home: &Path) -> Vec<PathBuf> {
    ROOTS.iter().map(|p| home.join(p)).filter(|p| p.is_dir()).collect()
}

/// Candidate Steam install roots: where the registry says Steam is, then
/// the default install folder.
#[cfg(windows)]
fn steam_roots(_home: &Path) -> Vec<PathBuf> {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
    let registry = [
        (CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
        (LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"),
        (LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath"),
    ];
    let from_registry = registry
        .into_iter()
        .filter_map(|(key, path, value)| key.open(path).and_then(|k| k.get_string(value)).ok())
        .map(PathBuf::from);
    let defaults = ["ProgramFiles(x86)", "ProgramFiles"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|dir| PathBuf::from(dir).join("Steam"));
    // The same folder spelt differently is removed by `library_folders`.
    from_registry.chain(defaults).filter(|p| p.is_dir()).collect()
}

/// Steam roots that are links to folders this process can't see, such as
/// a Steam install on another drive when running sandboxed. Returns where
/// they point, resolved through any chain of links.
#[cfg(unix)]
pub fn unreachable_roots(home: &Path) -> Vec<PathBuf> {
    let mut targets = BTreeSet::new();
    for root in ROOTS.iter().map(|p| home.join(p)) {
        let mut path = root;
        // Follow the links by hand: the final target is what's missing.
        for _ in 0..8 {
            match std::fs::read_link(&path) {
                Ok(target) => {
                    path = if target.is_absolute() {
                        target
                    } else {
                        path.parent().unwrap_or(Path::new("/")).join(target)
                    }
                }
                Err(_) => break,
            }
        }
        if !path.exists() && path.is_absolute() && std::fs::symlink_metadata(&path).is_err() && !path.starts_with(home) {
            targets.insert(path);
        }
    }
    targets.into_iter().collect()
}

/// The `flatpak override` that lets the app `app_id` see `roots`, quoted
/// so it can be pasted into bash, zsh or fish.
pub fn flatpak_override_command(app_id: &str, roots: &[PathBuf]) -> String {
    let paths: Vec<String> = roots.iter().map(|p| shell_quote(&format!("--filesystem={}", p.display()))).collect();
    format!("flatpak override --user {} {}", paths.join(" "), shell_quote(app_id))
}

/// `word` as one shell word: left alone when it has only safe characters,
/// else in single quotes with each `'` written as `'\''`.
fn shell_quote(word: &str) -> String {
    let safe = !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "_-./:,@%+=".contains(c));
    if safe {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Only a sandbox hides folders, and there's none on Windows.
#[cfg(windows)]
pub fn unreachable_roots(_home: &Path) -> Vec<PathBuf> {
    Vec::new()
}

/// Every Steam library folder known on this machine, deduplicated.
pub fn library_folders(home: &Path) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut libraries = Vec::new();
    let mut add = |path: PathBuf| {
        let key = path.canonicalize().unwrap_or_else(|_| path.clone());
        if path.is_dir() && seen.insert(key) {
            libraries.push(path);
        }
    };

    for root in steam_roots(home) {
        add(root.clone());
        for vdf in ["steamapps/libraryfolders.vdf", "config/libraryfolders.vdf"] {
            if let Ok(src) = std::fs::read_to_string(root.join(vdf)) {
                for path in vdf_values(&src, "path") {
                    add(PathBuf::from(path));
                }
            }
        }
    }
    libraries
}

/// Workshop content directories for `app_id` across all libraries.
pub fn workshop_dirs(home: &Path, app_id: u32) -> Vec<PathBuf> {
    library_folders(home)
        .into_iter()
        .map(|lib| lib.join("steamapps/workshop/content").join(app_id.to_string()))
        .filter(|p| p.is_dir())
        .collect()
}

/// The Stellaris user directory (`~/.local/share/Paradox Interactive/Stellaris`,
/// looked up on the host when sandboxed; `Documents\Paradox Interactive\Stellaris`
/// on Windows).
pub fn stellaris_user_dir() -> PathBuf {
    crate::platform::paradox_dir().join("Stellaris")
}

/// Picks the Stellaris user directory: the native one for a native build,
/// or the Steam Proton prefix's `Documents/Paradox Interactive/Stellaris` when
/// running the Windows build (`stellaris.exe`) on Unix.
pub fn resolve_stellaris_user_dir(libraries: &[PathBuf], game: Option<(&Path, bool)>) -> PathBuf {
    #[cfg(unix)]
    {
        let native = stellaris_user_dir();
        match game {
            Some((dir, true)) => proton_user_dir(libraries, Some(dir)).unwrap_or(native),
            Some((_, false)) => native,
            None if native.is_dir() => native,
            None => proton_user_dir(libraries, None).unwrap_or(native),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (libraries, game);
        stellaris_user_dir()
    }
}

#[cfg(unix)]
fn proton_user_dir(libraries: &[PathBuf], game_dir: Option<&Path>) -> Option<PathBuf> {
    const REL: &str = "pfx/drive_c/users/steamuser/Documents/Paradox Interactive/Stellaris";
    let mut candidates = Vec::new();
    if let Some(compat) = std::env::var_os("STEAM_COMPAT_DATA_PATH").filter(|v| !v.is_empty()) {
        candidates.push(PathBuf::from(compat).join(REL));
    }
    if let Some(steamapps) = game_dir.and_then(|d| d.parent()).and_then(|d| d.parent()) {
        candidates.push(steamapps.join("compatdata").join(STELLARIS_APP_ID.to_string()).join(REL));
    }
    for lib in libraries {
        candidates.push(lib.join("steamapps/compatdata").join(STELLARIS_APP_ID.to_string()).join(REL));
    }
    candidates
        .iter()
        .find(|p| p.join(super::launcher_db::FILE_NAME).is_file())
        .cloned()
        .or_else(|| candidates.into_iter().find(|p| p.is_dir()))
}

#[derive(Debug, PartialEq)]
enum Token {
    Str(String),
    Open,
    Close,
}

/// Splits a Valve KeyValues document (`.vdf`, `.acf`) into tokens.
fn vdf_tokens(src: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => {
                            if let Some(escaped) = chars.next() {
                                s.push(escaped);
                            }
                        }
                        _ => s.push(c),
                    }
                }
                tokens.push(Token::Str(s));
            }
            '{' => tokens.push(Token::Open),
            '}' => tokens.push(Token::Close),
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    tokens
}

/// Values of every `"key" "value"` pair named `key` in a Valve KeyValues
/// document, at any depth. Enough for `libraryfolders.vdf`.
fn vdf_values(src: &str, key: &str) -> Vec<String> {
    vdf_tokens(src)
        .windows(2)
        .filter_map(|w| match (&w[0], &w[1]) {
            (Token::Str(k), Token::Str(v)) if k.eq_ignore_ascii_case(key) => Some(v.clone()),
            _ => None,
        })
        .collect()
}

/// The Workshop items Steam has installed for an app, from the manifest next
/// to its content folder (`steamapps/workshop/appworkshop_<app>.acf`).
/// `content_dir` is `steamapps/workshop/content/<app>`. `None` when there is
/// no readable manifest.
pub fn installed_items(content_dir: &Path) -> Option<Vec<u64>> {
    let app = content_dir.file_name()?.to_str()?;
    let acf = content_dir.parent()?.parent()?.join(format!("appworkshop_{app}.acf"));
    Some(installed_in(&std::fs::read_to_string(acf).ok()?))
}

fn installed_in(src: &str) -> Vec<u64> {
    items_in(&vdf_tokens(src), "WorkshopItemsInstalled").into_iter().map(|(id, _)| id).collect()
}

/// The items in the manifest's block `section`, with each one's
/// `"key" "value"` pairs, in file order.
fn items_in(tokens: &[Token], section: &str) -> Vec<(u64, HashMap<String, String>)> {
    let Some(start) = tokens
        .windows(2)
        .position(|w| matches!(&w[0], Token::Str(k) if k == section) && w[1] == Token::Open)
    else {
        return Vec::new();
    };
    let mut items: Vec<(u64, HashMap<String, String>)> = Vec::new();
    let mut depth = 0;
    let mut i = start + 1;
    while let Some(token) = tokens.get(i) {
        match token {
            Token::Open => depth += 1,
            Token::Close => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            // Item ids are the keys of the blocks directly inside.
            Token::Str(key) if depth == 1 && tokens.get(i + 1) == Some(&Token::Open) => {
                if let Ok(id) = key.parse() {
                    items.push((id, HashMap::new()));
                }
            }
            Token::Str(key) if depth == 2 => {
                if let (Some(Token::Str(value)), Some((_, fields))) = (tokens.get(i + 1), items.last_mut()) {
                    fields.insert(key.clone(), value.clone());
                    i += 1;
                }
            }
            Token::Str(_) => {}
        }
        i += 1;
    }
    items
}

/// What Steam says about a Workshop item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemState {
    Installed,
    /// Installed, but Steam has a newer version it hasn't finished
    /// downloading.
    UpdatePending,
    /// Subscribed, but not downloaded yet.
    Downloading,
    /// Not in Steam's manifest: unsubscribed, or removed from the
    /// Workshop.
    Unsubscribed,
}

/// The state of every Workshop item Steam knows about for the app whose
/// content folders are `content_dirs`. `None` when no manifest could be
/// read, so nothing can be said about any item.
pub fn item_states(content_dirs: &[PathBuf]) -> Option<HashMap<u64, ItemState>> {
    let mut states = HashMap::new();
    let mut read_any = false;
    for dir in content_dirs {
        let (Some(app), Some(workshop)) = (dir.file_name().and_then(|a| a.to_str()), dir.parent().and_then(Path::parent)) else {
            continue;
        };
        let Ok(src) = std::fs::read_to_string(workshop.join(format!("appworkshop_{app}.acf"))) else {
            continue;
        };
        read_any = true;
        for (id, state) in states_in(&src) {
            // An item in two libraries counts as installed if either has it.
            let entry = states.entry(id).or_insert(state);
            if state == ItemState::Installed {
                *entry = state;
            }
        }
    }
    read_any.then_some(states)
}

/// When Steam last updated each installed Workshop item (Unix time), for
/// the app whose content folders are `content_dirs`.
pub fn updated_times(content_dirs: &[PathBuf]) -> HashMap<u64, u64> {
    let mut times = HashMap::new();
    for dir in content_dirs {
        let (Some(app), Some(workshop)) = (dir.file_name().and_then(|a| a.to_str()), dir.parent().and_then(Path::parent)) else {
            continue;
        };
        let Ok(src) = std::fs::read_to_string(workshop.join(format!("appworkshop_{app}.acf"))) else {
            continue;
        };
        for (id, details) in items_in(&vdf_tokens(&src), "WorkshopItemsInstalled") {
            if let Some(t) = details.get("timeupdated").and_then(|t| t.parse::<u64>().ok()) {
                let entry = times.entry(id).or_insert(t);
                *entry = (*entry).max(t);
            }
        }
    }
    times
}

fn states_in(src: &str) -> HashMap<u64, ItemState> {
    let tokens = vdf_tokens(src);
    let installed: HashMap<u64, HashMap<String, String>> = items_in(&tokens, "WorkshopItemsInstalled").into_iter().collect();
    let mut states: HashMap<u64, ItemState> = installed.keys().map(|&id| (id, ItemState::Installed)).collect();
    for (id, details) in items_in(&tokens, "WorkshopItemDetails") {
        let newer = |current: &str, latest: &str| match (details.get(current), details.get(latest)) {
            (Some(c), Some(l)) => c != l && !l.is_empty() && l != "0",
            _ => false,
        };
        let state = if !installed.contains_key(&id) {
            ItemState::Downloading
        } else if newer("manifest", "latest_manifest") || newer("timeupdated", "latest_timeupdated") {
            ItemState::UpdatePending
        } else {
            ItemState::Installed
        };
        states.insert(id, state);
    }
    states
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_override_command_names_every_folder_and_the_app() {
        let roots = [PathBuf::from("/mnt/games/Steam"), PathBuf::from("/data/steam")];

        assert_eq!(
            flatpak_override_command("io.example.App", &roots),
            "flatpak override --user --filesystem=/mnt/games/Steam --filesystem=/data/steam io.example.App"
        );
    }

    #[test]
    fn the_override_command_quotes_folders_with_spaces_and_quotes() {
        let roots = [PathBuf::from("/mnt/My Games/Steam"), PathBuf::from("/data/it's $HOME")];

        assert_eq!(
            flatpak_override_command("io.example.App", &roots),
            r"flatpak override --user '--filesystem=/mnt/My Games/Steam' '--filesystem=/data/it'\''s $HOME' io.example.App"
        );
    }

    #[test]
    fn lists_installed_workshop_items() {
        let acf = "\"AppWorkshop\"\n{\n\t\"appid\"\t\"281990\"\n\t\"WorkshopItemsInstalled\"\n\t{\n\t\t\"865040033\"\n\t\t{\n\t\t\t\"size\"\t\"1\"\n\t\t}\n\t\t\"1067631798\"\n\t\t{\n\t\t\t\"size\"\t\"2\"\n\t\t}\n\t}\n\t\"WorkshopItemDetails\"\n\t{\n\t\t\"999\"\n\t\t{\n\t\t}\n\t}\n}\n";
        assert_eq!(installed_in(acf), [865040033, 1067631798]);
        assert_eq!(installed_in("\"AppWorkshop\" { }"), Vec::<u64>::new());
    }

    #[test]
    fn reads_what_steam_says_about_each_item() {
        let acf = r#""AppWorkshop"
{
	"WorkshopItemsInstalled"
	{
		"1" { "size" "1" "timeupdated" "100" "manifest" "a" }
		"2" { "size" "1" "timeupdated" "100" "manifest" "b" }
		"3" { "size" "1" "timeupdated" "100" "manifest" "c" }
	}
	"WorkshopItemDetails"
	{
		"1" { "manifest" "a" "timeupdated" "100" "latest_timeupdated" "100" "latest_manifest" "a" }
		"2" { "manifest" "b" "timeupdated" "100" "latest_timeupdated" "200" "latest_manifest" "b2" }
		"4" { "manifest" "0" "timeupdated" "0" "latest_timeupdated" "300" "latest_manifest" "d" }
	}
}"#;
        let states = states_in(acf);
        assert_eq!(states[&1], ItemState::Installed);
        assert_eq!(states[&2], ItemState::UpdatePending);
        assert_eq!(states[&3], ItemState::Installed, "no details: as installed");
        assert_eq!(states[&4], ItemState::Downloading);
        assert_eq!(states.len(), 4);

        let root = std::env::temp_dir().join(format!("drukhal-steam-states-{}", std::process::id()));
        let content = root.join("steamapps/workshop/content/281990");
        std::fs::create_dir_all(&content).unwrap();
        assert_eq!(item_states(std::slice::from_ref(&content)), None, "no manifest, nothing known");
        std::fs::write(root.join("steamapps/workshop/appworkshop_281990.acf"), acf).unwrap();
        assert_eq!(item_states(&[content]).unwrap()[&2], ItemState::UpdatePending);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn reports_links_to_missing_folders() {
        let home = std::env::temp_dir().join(format!("drukhal-steam-links-{}", std::process::id()));
        std::fs::create_dir_all(home.join(".local/share")).unwrap();
        std::os::unix::fs::symlink("/nonexistent/drive/Steam", home.join(".local/share/Steam")).unwrap();
        assert_eq!(unreachable_roots(&home), [PathBuf::from("/nonexistent/drive/Steam")]);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reads_library_paths() {
        let src = r#""libraryfolders"
{
	"0"
	{
		"path"		"/home/u/.local/share/Steam"
		"apps" { "281990" "123" }
	}
	"1" { "path" "/mnt/games/Steam" }
}"#;
        assert_eq!(vdf_values(src, "path"), vec!["/home/u/.local/share/Steam", "/mnt/games/Steam"]);
    }

    #[test]
    #[cfg(unix)]
    fn resolves_proton_user_dir_for_windows_build() {
        let root = std::env::temp_dir().join(format!("drukhal-proton-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lib_a = root.join("lib_a");
        let lib_b = root.join("lib_b");
        let game_dir = lib_b.join("steamapps/common/Stellaris");
        let proton_b = lib_b.join("steamapps/compatdata/281990/pfx/drive_c/users/steamuser/Documents/Paradox Interactive/Stellaris");
        let proton_a = lib_a.join("steamapps/compatdata/281990/pfx/drive_c/users/steamuser/Documents/Paradox Interactive/Stellaris");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::create_dir_all(&proton_a).unwrap();
        std::fs::create_dir_all(&proton_b).unwrap();

        let libs = vec![lib_a.clone(), lib_b.clone()];
        // Prefers the Steam library where the game itself lives.
        assert_eq!(resolve_stellaris_user_dir(&libs, Some((&game_dir, true))), proton_b);
        // Native build keeps the native Paradox dir.
        assert_eq!(resolve_stellaris_user_dir(&libs, Some((&game_dir, false))), stellaris_user_dir());

        // When the game library has no compatdata, falls back to another library's prefix.
        std::fs::remove_dir_all(&proton_b).unwrap();
        assert_eq!(resolve_stellaris_user_dir(&libs, Some((&game_dir, true))), proton_a);

        std::fs::remove_dir_all(&root).unwrap();
    }
}
