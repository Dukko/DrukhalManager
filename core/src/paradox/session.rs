//! Following a game session from its files, for when the game can't be
//! waited on (the Flatpak starts it through Steam, outside the sandbox).
//!
//! Stellaris rewrites its logs as it starts. It writes `settings.txt` as it
//! quits, but not as it starts, and leaves a folder in `crashes` when it
//! crashes.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Quit,
    Crashed,
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Whether a session started at or after `since`.
pub fn started(user_dir: &Path, since: SystemTime) -> bool {
    modified(&user_dir.join("logs/system.log")).is_some_and(|t| t >= since)
}

/// How the session that started at or after `since` ended, if it has.
pub fn ended(user_dir: &Path, since: SystemTime) -> Option<Ended> {
    let crashed = std::fs::read_dir(user_dir.join("crashes"))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .any(|e| e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t >= since));
    if crashed {
        return Some(Ended::Crashed);
    }
    modified(&user_dir.join("settings.txt")).is_some_and(|t| t >= since).then_some(Ended::Quit)
}

/// The save the game continues with `--continuelastsave`, from
/// `continue_game.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastSave {
    /// The campaign's folder under the user directory, e.g.
    /// `save games/omnian_1`, which holds all of its saves.
    pub folder: String,
    /// The empire's name.
    pub empire: String,
    /// The in-game date, e.g. `2370.07.01`.
    pub date: String,
}

/// The save the game would continue, if it's still there.
pub fn last_save(user_dir: &Path) -> Option<LastSave> {
    let src = std::fs::read_to_string(user_dir.join("continue_game.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&src).ok()?;
    let field = |k: &str| json.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|v| !v.is_empty());
    // "save games/<empire>_<id>/<name>", without the extension.
    let save = field("filename").or_else(|| field("title"))?;
    let path = user_dir.join(save);
    // Not `with_extension`: the name's date has dots in it.
    if !path.is_file() && !user_dir.join(format!("{save}.sav")).is_file() {
        return None;
    }
    let folder = save.rsplit_once('/').map_or("", |(folder, _)| folder).to_owned();
    Some(LastSave {
        folder,
        empire: field("desc").unwrap_or("your empire").to_owned(),
        date: field("date").unwrap_or_default().to_owned(),
    })
}

/// Whether the game saved, or continued, a game at or after `since`.
pub fn saved_since(user_dir: &Path, since: SystemTime) -> bool {
    modified(&user_dir.join("continue_game.json")).is_some_and(|t| t >= since)
}

/// A `.sav` file in the game's save folder, as the Saves page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveFile {
    /// Its folder under the user directory, e.g. `save games/omnian_1`.
    pub folder: String,
    /// The file name without `.sav`.
    pub name: String,
    pub path: PathBuf,
    /// When the file was written, in Unix seconds.
    pub modified: u64,
}

/// The empire a campaign's folder name suggests, e.g. `omnian_1` -> `Omnian`.
fn empire_from(folder: &str) -> String {
    let mut parts: Vec<&str> = folder.rsplit('/').next().unwrap_or(folder).split('_').collect();
    if parts.len() > 1 && parts.last().is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
        parts.pop();
    }
    let name = parts.join(" ");
    let mut out = String::new();
    let mut upper = true;
    for c in name.chars() {
        if c.is_alphabetic() && upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
            upper = c.is_whitespace();
        }
    }
    out.trim().to_owned()
}

/// The `yyyy.mm.dd` in a save's file name, if it has one.
fn date_from(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    for start in 0..chars.len().saturating_sub(9) {
        let slice = &chars[start..start + 10];
        if !slice.iter().all(char::is_ascii) {
            continue;
        }
        let part: String = slice.iter().collect();
        let bytes = part.as_bytes();
        if bytes[4] == b'.' && bytes[7] == b'.' && [0, 1, 2, 3, 5, 6, 8, 9].iter().all(|&i| bytes[i].is_ascii_digit()) {
            return part;
        }
    }
    String::new()
}

/// Every `.sav` under `user_dir/save games`, most recently written first.
/// Save folders hold one campaign each; a missing or unreadable folder is
/// simply empty.
pub fn save_files(user_dir: &Path) -> Vec<SaveFile> {
    let root = user_dir.join("save games");
    let Ok(campaigns) = std::fs::read_dir(&root) else { return Vec::new() };
    let mut files = Vec::new();
    for campaign in campaigns.flatten() {
        let Ok(kind) = campaign.file_type() else { continue };
        if !kind.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(campaign.path()) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("sav")) || !path.is_file() {
                continue;
            }
            let Some(name) = path.file_stem().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            files.push(SaveFile {
                folder: format!("save games/{}", campaign.file_name().to_string_lossy()),
                name,
                path,
                modified,
            });
        }
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.modified));
    files
}

/// Points `continue_game.json` at `file`, so launching with the game's
/// continue option continues that save rather than whatever was last saved. Keeps the other
/// fields the game wrote, if the file is valid JSON.
pub fn select_save(user_dir: &Path, file: &SaveFile) -> Result<(), String> {
    let path = user_dir.join("continue_game.json");
    let mut json: serde_json::Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    let title = format!("{}/{}", file.folder, file.name);
    let date = date_from(&file.name);
    let empire = empire_from(&file.folder);
    let object = json.as_object_mut().ok_or_else(|| "continue_game.json isn't an object".to_owned())?;
    object.insert("title".to_owned(), serde_json::Value::String(title.clone()));
    object.insert("filename".to_owned(), serde_json::Value::String(title));
    object.insert("desc".to_owned(), serde_json::Value::String(empire));
    object.insert("date".to_owned(), serde_json::Value::String(date));
    let bytes = serde_json::to_vec_pretty(&json).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    crate::platform::rename(tmp, path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn follows_a_session() {
        let dir = std::env::temp_dir().join(format!("drukhal-session-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::create_dir_all(dir.join("crashes")).unwrap();
        std::fs::write(dir.join("settings.txt"), "").unwrap();
        std::fs::write(dir.join("logs/system.log"), "").unwrap();
        std::fs::create_dir(dir.join("crashes/stellaris_old")).unwrap();
        // Everything above is from an earlier session.
        let since = SystemTime::now() + Duration::from_millis(50);
        assert!(!started(&dir, since));
        assert_eq!(ended(&dir, since), None);

        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(dir.join("logs/system.log"), "starting").unwrap();
        assert!(started(&dir, since));
        assert_eq!(ended(&dir, since), None, "still running");

        std::fs::write(dir.join("settings.txt"), "quit").unwrap();
        assert_eq!(ended(&dir, since), Some(Ended::Quit));
        std::fs::create_dir(dir.join("crashes/stellaris_new")).unwrap();
        assert_eq!(ended(&dir, since), Some(Ended::Crashed));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_the_save_to_continue() {
        let dir = std::env::temp_dir().join(format!("drukhal-continue-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("save games/omnian_1")).unwrap();
        assert_eq!(super::last_save(&dir), None);
        std::fs::write(
            dir.join("continue_game.json"),
            "{\n\t\"title\":\t\"save games/omnian_1/autosave_2370.07.01\",\n\t\"desc\":\t\"Omnian Animus\",\n\t\"date\":\t\"2370.07.01\"\n}\n",
        )
        .unwrap();
        assert_eq!(super::last_save(&dir), None, "the save was deleted");
        std::fs::write(dir.join("save games/omnian_1/autosave_2370.07.01.sav"), "").unwrap();
        assert_eq!(
            super::last_save(&dir),
            Some(super::LastSave {
                folder: "save games/omnian_1".into(),
                empire: "Omnian Animus".into(),
                date: "2370.07.01".into()
            })
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lists_and_selects_save_files() {
        let dir = std::env::temp_dir().join(format!("drukhal-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("save games/omnian_1")).unwrap();
        std::fs::create_dir_all(dir.join("save games/other_2")).unwrap();
        std::fs::write(dir.join("save games/omnian_1/autosave_2370.07.01.sav"), "").unwrap();
        std::fs::write(dir.join("save games/other_2/war_2400.01.02.sav"), "").unwrap();
        std::fs::write(dir.join("save games/other_2/readme.txt"), "").unwrap();
        let files = super::save_files(&dir);
        assert_eq!(files.len(), 2, "only .sav files");
        assert!(files.iter().all(|f| f.folder.starts_with("save games/")));
        let file = files.iter().find(|f| f.name.starts_with("autosave")).unwrap();
        super::select_save(&dir, file).unwrap();
        let last = super::last_save(&dir).unwrap();
        assert_eq!(last.folder, "save games/omnian_1");
        assert_eq!(last.date, "2370.07.01");
        assert_eq!(last.empire, "Omnian");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_dates_and_folder_names() {
        assert_eq!(super::date_from("autosave_2370.07.01"), "2370.07.01");
        assert_eq!(super::date_from("ironman"), "");
        assert_eq!(super::date_from("ééééé.12.34"), "");
        assert_eq!(super::empire_from("save games/omnian_1"), "Omnian");
        assert_eq!(super::empire_from("save games/the_great_7"), "The Great");
    }
}
