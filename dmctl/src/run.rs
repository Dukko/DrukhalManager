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
    clear_recorded_game_pids();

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
    record_game_pids(&[pid]);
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KillResult {
    pub was_running: bool,
    pub targeted: Vec<ProcessInfo>,
    pub reaped: Vec<ProcessInfo>,
    pub survivors: Vec<ProcessInfo>,
    pub still_alive: bool,
}

fn game_pids_file() -> PathBuf {
    drukhal_core::platform::data_dir().join("locks").join("game.pids")
}

fn record_game_pids(pids: &[u32]) {
    let path = game_pids_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body: String = pids.iter().map(|p| format!("{p}\n")).collect();
    let _ = std::fs::write(path, body);
}

fn read_recorded_game_pids() -> Vec<u32> {
    let Ok(raw) = std::fs::read_to_string(game_pids_file()) else {
        return Vec::new();
    };
    raw.lines().filter_map(|l| l.trim().parse::<u32>().ok()).collect()
}

fn clear_recorded_game_pids() {
    let _ = std::fs::remove_file(game_pids_file());
}

/// Terminates the recorded game PID tree plus any leftover `stellaris`, `dowser`,
/// `reaper`, or `CrashReporter` processes, then verifies via `/proc` scan.
pub fn kill_game() -> KillResult {
    let recorded = read_recorded_game_pids();
    let res = kill_pid_tree_and_leftovers(&recorded, true);
    if !res.still_alive {
        clear_recorded_game_pids();
    }
    res
}

fn kill_pid_tree_and_leftovers(recorded_roots: &[u32], include_leftovers: bool) -> KillResult {
    let targets = collect_targets(recorded_roots, include_leftovers);
    if targets.is_empty() {
        return KillResult {
            was_running: false,
            targeted: Vec::new(),
            reaped: Vec::new(),
            survivors: Vec::new(),
            still_alive: false,
        };
    }

    #[cfg(unix)]
    {
        for p in &targets {
            let _ = Command::new("kill").args(["-TERM", &p.pid.to_string()]).status();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !any_pid_alive(&targets) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let remaining_alive: Vec<&ProcessInfo> = targets.iter().filter(|p| is_pid_alive(p.pid)).collect();
        if !remaining_alive.is_empty() {
            for p in remaining_alive {
                let _ = Command::new("kill").args(["-KILL", &p.pid.to_string()]).status();
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    // Verify with a fresh process scan and report what was actually reaped.
    let mut reaped = Vec::new();
    let mut survivors = Vec::new();
    for p in &targets {
        if is_pid_alive(p.pid) {
            survivors.push(p.clone());
        } else {
            reaped.push(p.clone());
        }
    }
    if include_leftovers {
        for leftover in find_leftover_game_processes() {
            if !survivors.iter().any(|s| s.pid == leftover.pid) {
                survivors.push(leftover);
            }
        }
    }

    let still_alive = !survivors.is_empty();
    KillResult {
        was_running: true,
        targeted: targets,
        reaped,
        survivors,
        still_alive,
    }
}

fn collect_targets(recorded_roots: &[u32], include_leftovers: bool) -> Vec<ProcessInfo> {
    let mut by_pid: BTreeMap<u32, ProcessInfo> = BTreeMap::new();
    for info in collect_descendant_tree(recorded_roots) {
        by_pid.insert(info.pid, info);
    }
    if include_leftovers {
        for info in find_leftover_game_processes() {
            by_pid.entry(info.pid).or_insert(info);
        }
    }
    // Kill children/newer PIDs before parents.
    let mut list: Vec<ProcessInfo> = by_pid.into_values().collect();
    list.sort_by_key(|a| std::cmp::Reverse(a.pid));
    list
}

#[cfg(target_os = "linux")]
fn read_proc_ppid_and_comm(proc_dir: &Path) -> Option<(u32, String)> {
    let stat = std::fs::read_to_string(proc_dir.join("stat")).ok()?;
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat[open + 1..close].to_owned();
    let after = stat.get(close + 2..)?;
    let mut fields = after.split_whitespace();
    let _state = fields.next()?;
    let ppid = fields.next()?.parse::<u32>().ok()?;
    Some((ppid, comm))
}

fn collect_descendant_tree(roots: &[u32]) -> Vec<ProcessInfo> {
    #[cfg(target_os = "linux")]
    {
        if roots.is_empty() {
            return Vec::new();
        }
        let my_pid = std::process::id();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut procs: Vec<(u32, u32, String)> = Vec::new();
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid <= 1 || pid == my_pid {
                continue;
            }
            if let Some((ppid, comm)) = read_proc_ppid_and_comm(&entry.path()) {
                procs.push((pid, ppid, comm));
            }
        }

        let mut selected: BTreeMap<u32, String> = BTreeMap::new();
        let mut queue: Vec<u32> = Vec::new();
        for &root in roots {
            if let Some((pid, _, comm)) = procs.iter().find(|(p, _, _)| *p == root) {
                selected.insert(*pid, comm.clone());
                queue.push(*pid);
            }
        }
        while let Some(parent) = queue.pop() {
            for (pid, ppid, comm) in &procs {
                if *ppid == parent && !selected.contains_key(pid) {
                    selected.insert(*pid, comm.clone());
                    queue.push(*pid);
                }
            }
        }

        selected.into_iter().map(|(pid, name)| ProcessInfo { pid, name }).collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = roots;
        Vec::new()
    }
}

fn find_leftover_game_processes() -> Vec<ProcessInfo> {
    #[cfg(target_os = "linux")]
    {
        let my_pid = std::process::id();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid <= 1 || pid == my_pid {
                continue;
            }
            let proc_dir = entry.path();
            let comm = std::fs::read_to_string(proc_dir.join("comm")).unwrap_or_default().trim().to_owned();
            let comm_lower = comm.to_ascii_lowercase();
            let cmdline = std::fs::read(proc_dir.join("cmdline")).unwrap_or_default();
            let first_arg = cmdline.split(|&b| b == 0).next().unwrap_or_default();
            let exe_lower = String::from_utf8_lossy(first_arg).to_ascii_lowercase();
            let exe_base = exe_lower.rsplit('/').next().unwrap_or(&exe_lower);

            let is_exact_target =
                matches!(comm_lower.as_str(), "stellaris" | "dowser" | "crashreporter") || matches!(exe_base, "stellaris" | "dowser" | "crashreporter");

            let is_stellaris_reaper = (comm_lower == "reaper" || exe_base == "reaper") && {
                let full_cmd = String::from_utf8_lossy(&cmdline).to_ascii_lowercase();
                full_cmd.contains("281990") || full_cmd.contains("stellaris")
            };

            if is_exact_target || is_stellaris_reaper {
                found.push(ProcessInfo { pid, name: comm });
            }
        }
        found.sort_by_key(|p| p.pid);
        found
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

fn is_pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        let stat_path = Path::new("/proc").join(pid.to_string()).join("stat");
        let Ok(stat) = std::fs::read_to_string(stat_path) else {
            return false;
        };
        // Treat zombies ('Z') as already reaped/dead for exit verification.
        if let Some(close) = stat.rfind(')')
            && let Some(state) = stat.get(close + 2..).and_then(|s| s.split_whitespace().next())
            && state == "Z"
        {
            return false;
        }
        true
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}

fn any_pid_alive(list: &[ProcessInfo]) -> bool {
    list.iter().any(|p| is_pid_alive(p.pid))
}

fn is_stellaris_or_dowser_alive() -> bool {
    let leftovers = find_leftover_game_processes();
    if !leftovers.is_empty() {
        let pids: Vec<u32> = leftovers.iter().map(|p| p.pid).collect();
        record_game_pids(&pids);
        return true;
    }
    false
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

    #[test]
    fn kill_pid_tree_reaps_parent_and_child_and_verifies() {
        let mut child = Command::new("sh")
            .args(["-c", "sleep 30 & wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let root_pid = child.id();
        std::thread::sleep(Duration::from_millis(150));

        let res = kill_pid_tree_and_leftovers(&[root_pid], false);
        let _ = child.wait();
        assert!(res.was_running);
        assert!(res.reaped.len() >= 2, "expected parent and child reaped, got {:?}", res.reaped);
        assert!(res.reaped.iter().any(|p| p.pid == root_pid));
        assert!(res.survivors.is_empty(), "unexpected survivors: {:?}", res.survivors);
        assert!(!res.still_alive);
    }
}
