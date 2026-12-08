//! Stellaris crash directory parser (`crashes/stellaris_*`).
//!
//! Extracts stack signature (first 3 offsets), session length, mod list
//! comparison (`dlc_load.json` vs `meta.yml`), and patch files marked
//! `"using the one at file:"` in `error.log`.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrashReport {
    pub crash_dir: PathBuf,
    pub exception: Option<String>,
    pub stack_offsets: Vec<String>,
    pub stack_signature: Option<String>,
    pub top_frames: Vec<String>,
    pub session_length_seconds: Option<f64>,
    pub session_length_raw: Option<String>,
    pub meta_date: Option<String>,
    pub app_version: Option<String>,
    pub mods_meta_yml: Vec<String>,
    pub enabled_mods_dlc_load: Option<Vec<String>>,
    pub only_in_meta_yml: Vec<String>,
    pub only_in_dlc_load: Vec<String>,
    pub error_log_path: Option<PathBuf>,
    pub error_log_lines: usize,
    pub using_patch_files: Vec<UsingPatchFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsingPatchFile {
    pub line_number: usize,
    pub file: String,
    pub raw_line: String,
    pub is_patch_file: bool,
}

#[derive(Deserialize)]
struct DlcLoad {
    #[serde(default)]
    enabled_mods: Vec<String>,
}

/// Returns the newest crash report under `user_dir/crashes`, preferring
/// `stellaris_*` directories and falling back to any subdirectory.
pub fn latest_crash(user_dir: &Path) -> Option<CrashReport> {
    let crashes_dir = user_dir.join("crashes");
    let entries = std::fs::read_dir(&crashes_dir).ok()?;
    let mut dirs: Vec<(bool, SystemTime, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_stellaris = name.starts_with("stellaris_");
            let modified = entry.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            Some((is_stellaris, modified, name, path))
        })
        .collect();
    // Prefer `stellaris_*` dirs, then newest modified timestamp, then name descending.
    dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)).then_with(|| b.2.cmp(&a.2)));
    for (_, _, _, path) in dirs {
        if let Ok(report) = parse_crash_dir(&path, Some(user_dir)) {
            return Some(report);
        }
    }
    None
}

/// Parses a Stellaris `crashes/stellaris_*` directory into a structured report.
pub fn parse_crash_dir(crash_dir: &Path, user_dir: Option<&Path>) -> io::Result<CrashReport> {
    if !crash_dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Crash directory not found: {}", crash_dir.display()),
        ));
    }

    let meta_text = std::fs::read_to_string(crash_dir.join("meta.yml")).ok();
    let (session_length_seconds, session_length_raw, meta_date, app_version, mods_meta_yml) = meta_text.as_deref().map(parse_meta_yml).unwrap_or_default();

    let exception_text = std::fs::read_to_string(crash_dir.join("exception.txt")).ok();
    let (exception, stack_offsets, top_frames) = exception_text.as_deref().map(parse_exception_txt).unwrap_or_default();
    let stack_signature = if stack_offsets.is_empty() {
        None
    } else {
        Some(stack_offsets.iter().take(3).cloned().collect::<Vec<_>>().join("|"))
    };

    let dlc_load_path = [Some(crash_dir.join("dlc_load.json")), user_dir.map(|u| u.join("dlc_load.json"))]
        .into_iter()
        .flatten()
        .find(|p| p.is_file());

    let enabled_mods_dlc_load = dlc_load_path
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<DlcLoad>(&s).ok())
        .map(|d| d.enabled_mods);

    let (only_in_meta_yml, only_in_dlc_load) = match &enabled_mods_dlc_load {
        Some(dlc) => diff_mod_lists(&mods_meta_yml, dlc),
        None => (Vec::new(), Vec::new()),
    };

    let error_log_path = [crash_dir.join("logs/error.log"), crash_dir.join("error.log")]
        .into_iter()
        .find(|p| p.is_file());

    let (error_log_lines, using_patch_files, log_session_secs, log_session_raw) = error_log_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| parse_error_log(&s))
        .unwrap_or_default();

    let session_length_seconds = session_length_seconds.or(log_session_secs);
    let session_length_raw = session_length_raw.or(log_session_raw);

    Ok(CrashReport {
        crash_dir: crash_dir.to_path_buf(),
        exception,
        stack_offsets,
        stack_signature,
        top_frames,
        session_length_seconds,
        session_length_raw,
        meta_date,
        app_version,
        mods_meta_yml,
        enabled_mods_dlc_load,
        only_in_meta_yml,
        only_in_dlc_load,
        error_log_path,
        error_log_lines,
        using_patch_files,
    })
}

fn diff_mod_lists(meta: &[String], dlc: &[String]) -> (Vec<String>, Vec<String>) {
    let meta_set: BTreeSet<&str> = meta.iter().map(String::as_str).collect();
    let dlc_set: BTreeSet<&str> = dlc.iter().map(String::as_str).collect();
    let only_meta = meta_set.difference(&dlc_set).map(|s| (*s).to_owned()).collect();
    let only_dlc = dlc_set.difference(&meta_set).map(|s| (*s).to_owned()).collect();
    (only_meta, only_dlc)
}

fn unquote_yaml(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\''))) {
        s[1..s.len() - 1].to_owned()
    } else {
        s.to_owned()
    }
}

type MetaParsed = (Option<f64>, Option<String>, Option<String>, Option<String>, Vec<String>);

fn parse_meta_yml(src: &str) -> MetaParsed {
    let mut session_seconds = None;
    let mut session_raw = None;
    let mut date = None;
    let mut version = None;
    let mut mods = Vec::new();
    let mut in_mods_list = false;
    let mut mods_indent = 0usize;

    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if in_mods_list {
            if trimmed.starts_with("- ") {
                let val = unquote_yaml(trimmed.trim_start_matches('-').trim());
                if !val.is_empty() {
                    mods.push(val);
                }
                continue;
            } else if indent <= mods_indent {
                in_mods_list = false;
            }
        }

        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = unquote_yaml(v);
            match key {
                "session_length" | "time_since_start" | "duration" if !val.is_empty() => {
                    session_raw = Some(val.clone());
                    if let Ok(secs) = val.trim_end_matches('s').trim().parse::<f64>() {
                        session_seconds = Some(secs);
                    }
                }
                "DateTime" | "date" | "timestamp" if date.is_none() && !val.is_empty() => {
                    date = Some(val);
                }
                "AppVersion" | "version" | "app_version" if version.is_none() && !val.is_empty() => {
                    version = Some(val);
                }
                "enabled_mods" | "mods" if val.is_empty() => {
                    in_mods_list = true;
                    mods_indent = indent;
                }
                other if is_numbered_mod_key(other) && !val.is_empty() => {
                    mods.push(val);
                }
                _ => {}
            }
        }
    }

    (session_seconds, session_raw, date, version, mods)
}

fn is_numbered_mod_key(key: &str) -> bool {
    key.strip_prefix("Mod_")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_exception_txt(src: &str) -> (Option<String>, Vec<String>, Vec<String>) {
    let mut exception = None;
    let mut offsets = Vec::new();
    let mut top_frames = Vec::new();
    let mut in_stack = false;

    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if in_stack && !top_frames.is_empty() {
                break;
            }
            continue;
        }
        if exception.is_none()
            && (trimmed.contains("Exception:") || trimmed.contains("Unhandled Exception") || trimmed.contains("SIG") || trimmed.starts_with("Application:"))
        {
            exception = Some(trimmed.to_owned());
        }
        if trimmed.contains("Stack Trace:") || trimmed.contains("Callstack:") {
            in_stack = true;
            continue;
        }
        if in_stack {
            if top_frames.len() < 10 {
                top_frames.push(trimmed.to_owned());
            }
            if offsets.len() < 8
                && let Some(off) = extract_stack_offset(trimmed)
            {
                offsets.push(off);
            }
        }
    }

    (exception, offsets, top_frames)
}

/// Extracts the first hex offset/address (e.g. `0x1a2b3c` or `+0x1a2b3c`) from a stack frame line.
fn extract_stack_offset(line: &str) -> Option<String> {
    let mut search = line;
    while let Some(pos) = search.find("0x") {
        let rest = &search[pos + 2..];
        let hex_len = rest.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
        if hex_len > 0 {
            return Some(format!("0x{}", &rest[..hex_len]));
        }
        search = &search[pos + 2..];
    }
    None
}

fn parse_error_log(src: &str) -> (usize, Vec<UsingPatchFile>, Option<f64>, Option<String>) {
    let mut total_lines = 0;
    let mut using = Vec::new();
    let mut first_ts: Option<(u32, &str)> = None;
    let mut last_ts: Option<(u32, &str)> = None;
    const NEEDLE: &str = "using the one at file:";

    for (idx, line) in src.lines().enumerate() {
        total_lines += 1;
        if let Some((secs, label)) = parse_hms_prefix(line) {
            if first_ts.is_none() {
                first_ts = Some((secs, label));
            }
            last_ts = Some((secs, label));
        }
        let lower = line.to_ascii_lowercase();
        if let Some(pos) = lower.find(NEEDLE) {
            let after = line[pos + NEEDLE.len()..].trim();
            let file = after
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|c| c == '"' || c == '\'' || c == ',' || c == ';')
                .to_owned();
            let file_lower = file.to_ascii_lowercase();
            let is_patch_file = file_lower.contains("drukhal_patch") || file_lower.contains("merged_patch") || file.contains("伞") || file.contains("!!!!!!");
            using.push(UsingPatchFile {
                line_number: idx + 1,
                file,
                raw_line: line.to_owned(),
                is_patch_file,
            });
        }
    }

    let (session_secs, session_raw) = match (first_ts, last_ts) {
        (Some((start, start_lbl)), Some((end, end_lbl))) => {
            let diff = if end >= start { end - start } else { end + 86_400 - start };
            (Some(diff as f64), Some(format!("{start_lbl}..{end_lbl} (error.log)")))
        }
        _ => (None, None),
    };

    (total_lines, using, session_secs, session_raw)
}

/// Parses a leading `[HH:MM:SS]` timestamp from a Clausewitz `error.log` line.
fn parse_hms_prefix(line: &str) -> Option<(u32, &str)> {
    let rest = line.strip_prefix('[')?;
    let end = rest.find(']')?;
    let ts = &rest[..end];
    let mut parts = ts.split(':');
    let h: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let s: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || h >= 24 || m >= 60 || s >= 60 {
        return None;
    }
    Some((h * 3600 + m * 60 + s, ts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_crash_dir_with_meta_exception_error_log_and_dlc_load() {
        let dir = std::env::temp_dir().join(format!("drukhal-core-crash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(
            dir.join("meta.yml"),
            "app:\n  version: \"3.14.15\"\ndate: \"2026-12-03 10:00:00\"\nsession_length: 42.5\nenabled_mods:\n  - \"mod/ugc_1.mod\"\n  - \"mod/ugc_2.mod\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("exception.txt"),
            "Application: Stellaris\nException: SIGSEGV\nDemangled Stack Trace:\n  ./stellaris (foo+0x12) [0x111111]\n  ./stellaris (bar+0x34) [0x222222]\n  ./stellaris (baz+0x56) [0x333333]\n  ./stellaris (qux+0x78) [0x444444]\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("logs/error.log"),
            "[10:00:01][parser.cpp:1]: Duplicate object, using the one at file: mod/drukhal_patch/common/zones/伞伞伞_drukhal_z.txt\n[10:00:02][other.cpp:2]: Normal warning\n",
        )
        .unwrap();
        std::fs::write(dir.join("dlc_load.json"), r#"{"enabled_mods":["mod/ugc_1.mod"]}"#).unwrap();

        let report = parse_crash_dir(&dir, None).unwrap();
        assert_eq!(report.stack_signature.as_deref(), Some("0x12|0x34|0x56"));
        assert_eq!(report.session_length_seconds, Some(42.5));
        assert_eq!(report.only_in_meta_yml, vec!["mod/ugc_2.mod"]);
        assert!(report.only_in_dlc_load.is_empty());
        assert_eq!(report.using_patch_files.len(), 1);
        assert!(report.using_patch_files[0].is_patch_file);
        assert_eq!(report.error_log_lines, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_real_stellaris_meta_yml_and_derives_session_length_from_error_log() {
        let dir = std::env::temp_dir().join(format!("drukhal-core-real-crash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(
            dir.join("meta.yml"),
            "DateTime: \"2026-12-03 08:38:52 -0600\"\nAppVersion: 4.6.1\nMod_1: \"mod/ugc_1.mod\"\nMod_2: mod/ugc_2.mod\nMod_10: mod/drukhal_patch.mod\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("logs/error.log"),
            "[08:38:10][parser.cpp:1]: Startup\n[08:38:52][crash.cpp:2]: Crash\n",
        )
        .unwrap();

        let report = parse_crash_dir(&dir, None).unwrap();
        assert_eq!(report.meta_date.as_deref(), Some("2026-12-03 08:38:52 -0600"));
        assert_eq!(report.app_version.as_deref(), Some("4.6.1"));
        assert_eq!(report.mods_meta_yml, vec!["mod/ugc_1.mod", "mod/ugc_2.mod", "mod/drukhal_patch.mod"]);
        assert_eq!(report.session_length_seconds, Some(42.0));
        assert_eq!(report.session_length_raw.as_deref(), Some("08:38:10..08:38:52 (error.log)"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn latest_crash_prefers_newest_stellaris_dir() {
        let user_dir = std::env::temp_dir().join(format!("drukhal-core-latest-crash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&user_dir);
        let old = user_dir.join("crashes/stellaris_2026-12-01_10-00-00");
        let newer = user_dir.join("crashes/stellaris_2026-12-08_10-00-00");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("meta.yml"), "AppVersion: 4.5.3\n").unwrap();
        std::fs::create_dir_all(&newer).unwrap();
        std::fs::write(newer.join("meta.yml"), "AppVersion: 4.6.1\n").unwrap();

        let report = latest_crash(&user_dir).unwrap();
        assert_eq!(report.app_version.as_deref(), Some("4.6.1"));
        assert_eq!(report.crash_dir, newer);

        let _ = std::fs::remove_dir_all(&user_dir);
    }
}
