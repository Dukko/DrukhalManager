//! Best-effort detection of running Stellaris or Paradox Launcher processes
//! before modifying `dlc_load.json` or `launcher-v2.sqlite`.
//!
//! Adapted from Codex: Stellaris `playsets/paradox_sync.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunningParadox {
    pub stellaris: bool,
    pub launcher: bool,
    /// True when running inside a Flatpak sandbox where host PIDs may be hidden.
    pub sandboxed: bool,
}

impl RunningParadox {
    pub fn any(self) -> bool {
        self.stellaris || self.launcher
    }
}

const STELLARIS_NAMES: &[&str] = &["stellaris", "stellaris.exe"];
const LAUNCHER_NAMES: &[&str] = &["paradox launcher", "paradox launcher.exe", "paradox launche", "dowser", "dowser.exe"];
const WRAPPER_TOKENS: &[&str] = &["wine", "proton", "reaper", "pressure-vessel", "steam-launch-wrapper"];

fn base_name(raw: &str) -> String {
    raw.trim()
        .trim_matches('"')
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Classifies a process command name and argv as `(stellaris, launcher)`.
pub fn classify_process(comm: &str, args: &[&str]) -> (bool, bool) {
    let mut candidates = Vec::new();
    let comm_lc = comm.trim().to_ascii_lowercase();
    if !comm_lc.is_empty() {
        candidates.push(comm_lc);
    }
    if let Some(first) = args.first() {
        let base = base_name(first);
        if !base.is_empty() {
            candidates.push(base);
        }
    }
    let is_wrapper = candidates.iter().any(|c| WRAPPER_TOKENS.iter().any(|tok| c.contains(tok)));
    if is_wrapper {
        for arg in args.iter().skip(1) {
            let base = base_name(arg);
            if base.ends_with(".exe") {
                candidates.push(base);
            }
        }
    }
    let stellaris = candidates.iter().any(|c| STELLARIS_NAMES.contains(&c.as_str()));
    let launcher = candidates.iter().any(|c| LAUNCHER_NAMES.contains(&c.as_str()));
    (stellaris, launcher)
}

/// Checks whether Stellaris or the Paradox Launcher is currently running.
/// Best-effort: unreadable `/proc` or sandbox PID namespaces return `false`.
pub fn running_paradox() -> RunningParadox {
    let sandboxed = crate::platform::is_flatpak();
    let mut status = RunningParadox {
        sandboxed,
        ..Default::default()
    };
    detect_platform(&mut status);
    status
}

#[cfg(target_os = "linux")]
fn detect_platform(status: &mut RunningParadox) {
    let self_pid = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else { return };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else { continue };
        if pid == self_pid {
            continue;
        }
        let path = entry.path();
        let comm = std::fs::read_to_string(path.join("comm")).unwrap_or_default();
        let cmdline_raw = std::fs::read(path.join("cmdline")).unwrap_or_default();
        let args_owned: Vec<String> = cmdline_raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        let args: Vec<&str> = args_owned.iter().map(String::as_str).collect();
        let (s, l) = classify_process(&comm, &args);
        status.stellaris |= s;
        status.launcher |= l;
        if status.stellaris && status.launcher {
            break;
        }
    }
}

#[cfg(target_os = "windows")]
fn detect_platform(status: &mut RunningParadox) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(out) = std::process::Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(image) = line.split(',').next() {
            let (s, l) = classify_process(image.trim_matches('"'), &[]);
            status.stellaris |= s;
            status.launcher |= l;
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn detect_platform(_status: &mut RunningParadox) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_native_and_proton_processes() {
        assert_eq!(classify_process("stellaris", &["/games/Stellaris/stellaris"]), (true, false));
        assert_eq!(classify_process("stellaris.exe", &[]), (true, false));
        assert_eq!(classify_process("dowser", &[]), (false, true));
        assert_eq!(classify_process("Paradox Launche", &["/opt/Paradox Launcher"]), (false, true));
        assert_eq!(
            classify_process("reaper", &["/steam/reaper", "SteamLaunch", "--", "proton", "run", r"C:\Games\stellaris.exe"]),
            (true, false)
        );
        assert_eq!(classify_process("wine64-preloader", &["wine", r"C:\Paradox\dowser.exe"]), (false, true));
        assert_eq!(classify_process("firefox", &["firefox", "https://stellaris.exe"]), (false, false));
    }
}
