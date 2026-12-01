//! A note left before the app hands over to an installer or to the new
//! version of a portable install, so the next start can say whether the
//! update happened. Neither of them can tell the user themselves: the
//! installer runs silently and the app has already quit.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const MARKER: &str = "pending.json";
/// The installer's own log, named in the note.
pub const SETUP_LOG: &str = "setup.log";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// The version being installed.
    pub version: String,
    /// Where to read what went wrong: the installer's log, or the app's.
    pub log: String,
    /// What the portable update recorded when it failed.
    #[serde(default)]
    pub error: Option<String>,
}

/// How an update turned out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Updated(String),
    Failed { version: String, log: String, error: Option<String> },
}

/// Where downloads, the installer's log and the note live.
pub fn dir() -> PathBuf {
    crate::platform::cache_dir().join("updates")
}

pub fn setup_log() -> PathBuf {
    dir().join(SETUP_LOG)
}

pub fn write(pending: &Pending) -> Result<(), String> {
    write_in(&dir(), pending)
}

fn write_in(dir: &Path, pending: &Pending) -> Result<(), String> {
    let failed = |e: String| tf!("Could not note the update for the next start: {error}", error = e);
    std::fs::create_dir_all(dir).map_err(|e| failed(e.to_string()))?;
    let json = serde_json::to_string(pending).map_err(|e| failed(e.to_string()))?;
    std::fs::write(dir.join(MARKER), json).map_err(|e| failed(e.to_string()))
}

/// Forgets the note, for an update that never started.
pub fn clear() {
    let _ = std::fs::remove_file(dir().join(MARKER));
}

/// Adds what went wrong to the note, if there is one.
pub fn record_error(error: &str) {
    let Some(mut pending) = read_in(&dir()) else { return };
    pending.error = Some(error.to_owned());
    if let Err(e) = write(&pending) {
        crate::diagnostics::log!("update", "{e}");
    }
}

fn read_in(dir: &Path) -> Option<Pending> {
    serde_json::from_str(&std::fs::read_to_string(dir.join(MARKER)).ok()?).ok()
}

/// What the note says happened, given the version running now.
fn outcome(pending: Pending, current: &str) -> Outcome {
    if super::is_newer(&pending.version, current) {
        Outcome::Failed {
            version: pending.version,
            log: pending.log,
            error: pending.error,
        }
    } else {
        Outcome::Updated(pending.version)
    }
}

/// Reads the note left by the last update, if any, and removes it. The
/// installer's log goes with it when the update worked.
pub fn take_outcome() -> Option<Outcome> {
    take_in(&dir(), super::CURRENT)
}

fn take_in(dir: &Path, current: &str) -> Option<Outcome> {
    let marker = dir.join(MARKER);
    if !marker.exists() {
        return None;
    }
    let pending = read_in(dir);
    let _ = std::fs::remove_file(&marker);
    let outcome = outcome(pending?, current);
    if matches!(outcome, Outcome::Updated(_)) {
        let _ = std::fs::remove_file(dir.join(SETUP_LOG));
    }
    Some(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drukhal-pending-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn note(version: &str) -> Pending {
        Pending {
            version: version.into(),
            log: "/logs/setup.log".into(),
            error: None,
        }
    }

    #[test]
    fn running_the_target_version_means_the_update_worked() {
        let dir = scratch("worked");
        write_in(&dir, &note("3.1.0")).unwrap();
        std::fs::write(dir.join(SETUP_LOG), "log").unwrap();
        assert_eq!(take_in(&dir, "3.1.0"), Some(Outcome::Updated("3.1.0".into())));
        assert!(!dir.join(MARKER).exists());
        assert!(!dir.join(SETUP_LOG).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn running_an_older_version_means_it_failed_and_the_log_is_kept() {
        let dir = scratch("failed");
        write_in(
            &dir,
            &Pending {
                error: Some("disk full".into()),
                ..note("3.1.0")
            },
        )
        .unwrap();
        std::fs::write(dir.join(SETUP_LOG), "log").unwrap();
        assert_eq!(
            take_in(&dir, "3.0.2"),
            Some(Outcome::Failed {
                version: "3.1.0".into(),
                log: "/logs/setup.log".into(),
                error: Some("disk full".into())
            })
        );
        assert!(!dir.join(MARKER).exists());
        assert!(dir.join(SETUP_LOG).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn without_a_note_there_is_nothing_to_say() {
        let dir = scratch("none");
        assert_eq!(take_in(&dir, "3.0.2"), None);
    }
}
