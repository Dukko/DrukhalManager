//! Supervised game boot (`dmctl run`) for the bisect loop.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use drukhal_core::paradox::steam;
use serde::{Deserialize, Serialize};

use crate::backup;
use crate::crash::{self, CrashReport};
use crate::ops::HeadlessEnv;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunMode {
    Steam,
    Direct,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub mode: RunMode,
    pub timeout_secs: u64,
    pub env: BTreeMap<String, String>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunResult {
    pub mode: RunMode,
    pub dry_run: bool,
    pub argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub display: Option<String>,
    pub gl_renderer: Option<String>,
    pub is_software_gl: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub wall_seconds: f64,
    pub new_crash_dirs: Vec<PathBuf>,
    pub crash_report: Option<CrashReport>,
}

pub fn execute_run(opts: &RunOptions) -> Result<RunResult, String> {
    let env = HeadlessEnv::load()?;
    let col = env.resolve_collection(None)?;
    let target = env.patch_target_for(col);

    // 1. Assert single-instance guard (same lock as rebuild + refuses if stellaris/dowser/GUI alive).
    let _lock = if opts.dry_run {
        backup::assert_no_conflicting_process().map_err(|e| format!("{e}"))?;
        None
    } else {
        Some(backup::acquire_collection_lock(&target.folder).map_err(|e| format!("{e}"))?)
    };

    let (program, args, cwd) = resolve_launch_command(opts.mode, env.game.as_ref().map(|g| g.dir.as_path()))?;
    let mut argv = Vec::with_capacity(1 + args.len());
    argv.push(program.clone());
    argv.extend(args.clone());

    let display = effective_display(&opts.env);
    let gl_renderer = probe_gl_renderer(&opts.env);
    let is_software_gl = gl_renderer.as_deref().is_some_and(is_software_renderer);

    if opts.dry_run {
        return Ok(RunResult {
            mode: opts.mode,
            dry_run: true,
            argv,
            cwd,
            env: opts.env.clone(),
            display,
            gl_renderer,
            is_software_gl,
            exit_code: None,
            timed_out: false,
            wall_seconds: 0.0,
            new_crash_dirs: Vec::new(),
            crash_report: None,
        });
    }

    if display.is_none() {
        return Err("Display required: neither DISPLAY nor WAYLAND_DISPLAY is set (game needs GL)".to_owned());
    }

    // 2. Snapshot crashes/ mtimes before launch.
    let crashes_dir = env.user_dir.join("crashes");
    let before = snapshot_crashes(&crashes_dir);

    // 3. Launch and wait for exit or timeout.
    let started = Instant::now();
    let timeout = Duration::from_secs(opts.timeout_secs);
    let mut cmd = Command::new(&program);
    cmd.args(&args);
    if let Some(dir) = &cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in &opts.env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());

    let (exit_code, mut timed_out) = spawn_and_wait_with_timeout(&mut cmd, timeout)?;

    // In Steam mode, `steam -applaunch 281990` may hand off to a running Steam
    // client and exit immediately while stellaris/dowser is starting.
    if opts.mode == RunMode::Steam && !timed_out && started.elapsed() < timeout {
        let remaining = timeout.saturating_sub(started.elapsed());
        if wait_for_steam_game_exit(remaining) {
            timed_out = true;
        }
    }

    let wall_seconds = started.elapsed().as_secs_f64();

    // 4. Detect any NEW crashes/stellaris_* dir and pipe newest through crash parser.
    let new_crash_dirs = find_new_crashes(&crashes_dir, &before);
    let crash_report = new_crash_dirs.first().and_then(|dir| crash::parse_crash_dir(dir, Some(&env.user_dir)).ok());

    Ok(RunResult {
        mode: opts.mode,
        dry_run: false,
        argv,
        cwd,
        env: opts.env.clone(),
        display,
        gl_renderer,
        is_software_gl,
        exit_code,
        timed_out,
        wall_seconds,
        new_crash_dirs,
        crash_report,
    })
}

fn resolve_launch_command(mode: RunMode, game_dir: Option<&Path>) -> Result<(String, Vec<String>, Option<PathBuf>), String> {
    match mode {
        RunMode::Steam => Ok(("steam".to_owned(), vec!["-applaunch".to_owned(), steam::STELLARIS_APP_ID.to_string()], None)),
        RunMode::Direct => {
            let dir = game_dir.ok_or_else(|| "Stellaris game directory not found".to_owned())?;
            let bin_name = if cfg!(windows) { "stellaris.exe" } else { "stellaris" };
            let exe = dir.join(bin_name);
            if !exe.is_file() {
                return Err(format!("Stellaris executable not found at {}", exe.display()));
            }
            Ok((exe.to_string_lossy().into_owned(), Vec::new(), Some(dir.to_path_buf())))
        }
    }
}

fn effective_display(overrides: &BTreeMap<String, String>) -> Option<String> {
    for key in ["WAYLAND_DISPLAY", "DISPLAY"] {
        if let Some(v) = overrides.get(key)
            && !v.is_empty()
        {
            return Some(format!("{key}={v}"));
        }
        if let Ok(v) = std::env::var(key)
            && !v.is_empty()
        {
            return Some(format!("{key}={v}"));
        }
    }
    None
}

fn probe_gl_renderer(overrides: &BTreeMap<String, String>) -> Option<String> {
    let mut cmd = Command::new("glxinfo");
    cmd.arg("-B");
    for (k, v) in overrides {
        cmd.env(k, v);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_glxinfo_renderer(&stdout)
}

fn parse_glxinfo_renderer(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("OpenGL renderer string:") {
            let val = rest.trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

fn is_software_renderer(renderer: &str) -> bool {
    let lower = renderer.to_ascii_lowercase();
    lower.contains("llvmpipe") || lower.contains("softpipe") || lower.contains("swrast")
}

fn spawn_and_wait_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<(Option<i32>, bool), String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Failed to spawn process: {e}"))?;
    let pid = child.id();
    let deadline = Instant::now() + timeout;

    loop {
        match child.try_wait().map_err(|e| format!("Failed to wait on child: {e}"))? {
            Some(status) => return Ok((status.code(), false)),
            None if Instant::now() >= deadline => {
                kill_process_tree(pid, &mut child);
                let _ = child.wait();
                return Ok((None, true));
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn kill_process_tree(pgid: u32, child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let target = format!("-{pgid}");
        let _ = Command::new("kill").args(["-TERM", &target]).status();
        std::thread::sleep(Duration::from_millis(500));
        let _ = Command::new("kill").args(["-KILL", &target]).status();
    }
    let _ = child.kill();
}

/// After `steam -applaunch` returns, wait briefly for `stellaris`/`dowser` to
/// appear, then wait until they exit or `remaining` elapses (returning `true` on timeout).
fn wait_for_steam_game_exit(remaining: Duration) -> bool {
    let deadline = Instant::now() + remaining;
    let appear_deadline = Instant::now() + Duration::from_secs(10).min(remaining);
    let mut saw_game = false;

    while Instant::now() < deadline {
        if is_stellaris_or_dowser_alive() {
            saw_game = true;
            std::thread::sleep(Duration::from_millis(250));
        } else if saw_game || Instant::now() >= appear_deadline {
            return false;
        } else {
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    if saw_game {
        kill_named_game_processes();
        true
    } else {
        false
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KillResult {
    pub was_running: bool,
    pub killed_pids: Vec<u32>,
    pub still_alive: bool,
}

/// Terminates any running `stellaris` or `dowser` processes (SIGTERM, then SIGKILL if needed).
pub fn kill_game() -> KillResult {
    let pids = find_game_pids();
    if pids.is_empty() {
        return KillResult {
            was_running: false,
            killed_pids: Vec::new(),
            still_alive: false,
        };
    }

    #[cfg(unix)]
    {
        for &pid in &pids {
            let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && is_stellaris_or_dowser_alive() {
            std::thread::sleep(Duration::from_millis(100));
        }
        if is_stellaris_or_dowser_alive() {
            for pid in find_game_pids() {
                let _ = Command::new("kill").args(["-KILL", &pid.to_string()]).status();
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    KillResult {
        was_running: true,
        killed_pids: pids,
        still_alive: is_stellaris_or_dowser_alive(),
    }
}

fn find_game_pids() -> Vec<u32> {
    #[cfg(target_os = "linux")]
    {
        let my_pid = std::process::id();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut pids = Vec::new();
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid == my_pid {
                continue;
            }
            let proc_dir = entry.path();
            let comm = std::fs::read_to_string(proc_dir.join("comm")).unwrap_or_default();
            let c = comm.trim().to_ascii_lowercase();
            let matched = c == "stellaris" || c == "dowser" || {
                std::fs::read(proc_dir.join("cmdline")).ok().is_some_and(|cmd| {
                    let first = cmd.split(|&b| b == 0).next().unwrap_or_default();
                    let exe = String::from_utf8_lossy(first).to_ascii_lowercase();
                    exe.ends_with("/stellaris") || exe.ends_with("/dowser")
                })
            };
            if matched {
                pids.push(pid);
            }
        }
        pids.sort_unstable();
        pids
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

fn is_stellaris_or_dowser_alive() -> bool {
    !find_game_pids().is_empty()
}

fn kill_named_game_processes() {
    let _ = kill_game();
}

fn snapshot_crashes(crashes_dir: &Path) -> BTreeMap<PathBuf, Option<SystemTime>> {
    let mut map = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(crashes_dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let mtime = entry.metadata().ok().and_then(|m| m.modified().ok());
            map.insert(path, mtime);
        }
    }
    map
}

fn find_new_crashes(crashes_dir: &Path, before: &BTreeMap<PathBuf, Option<SystemTime>>) -> Vec<PathBuf> {
    let after = snapshot_crashes(crashes_dir);
    let mut new_dirs: Vec<(Option<SystemTime>, PathBuf)> = after
        .into_iter()
        .filter(|(path, mtime)| match before.get(path) {
            None => true,
            Some(old_mtime) => mtime > old_mtime,
        })
        .map(|(path, mtime)| (mtime, path))
        .collect();
    new_dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    new_dirs.into_iter().map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_glxinfo_renderer_and_detects_llvmpipe() {
        let sample = "name of display: :99\nExtended renderer info (GLX_MESA_query_renderer):\n    Vendor: Mesa (0xffffffff)\n    OpenGL renderer string: llvmpipe (LLVM 19.1.7, 256 bits)\n    OpenGL version string: 4.5 (Compatibility Profile)\n";
        let r = parse_glxinfo_renderer(sample).unwrap();
        assert_eq!(r, "llvmpipe (LLVM 19.1.7, 256 bits)");
        assert!(is_software_renderer(&r));
        assert!(!is_software_renderer("AMD Radeon RX 7900 XTX (radeonsi, navi31)"));
    }

    #[test]
    fn detects_new_crash_dirs_by_snapshot_diff() {
        let base = std::env::temp_dir().join(format!("dmctl-run-crashes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("stellaris_old")).unwrap();
        let before = snapshot_crashes(&base);

        std::fs::create_dir_all(base.join("stellaris_new")).unwrap();
        let found = find_new_crashes(&base, &before);
        assert_eq!(found, vec![base.join("stellaris_new")]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn timeout_kills_child_process_tree() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let (code, timed_out) = spawn_and_wait_with_timeout(&mut cmd, Duration::from_millis(150)).unwrap();
        assert!(timed_out);
        assert!(code.is_none());
    }

    #[test]
    fn fast_exit_returns_exit_code_without_timeout() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exit 7"]);
        let (code, timed_out) = spawn_and_wait_with_timeout(&mut cmd, Duration::from_secs(5)).unwrap();
        assert!(!timed_out);
        assert_eq!(code, Some(7));
    }
}
