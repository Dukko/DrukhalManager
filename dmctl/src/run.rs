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

pub fn validate_env_overrides(overrides: &BTreeMap<String, String>) -> Result<(), String> {
    const BLOCKED_SUBSTRINGS: &[&str] = &[
        "_PATH",
        "_PATHS",
        "_FILES",
        "_FILENAMES",
        "_PRELOAD",
        "_LIBRARY",
        "_DRIVERS",
        "_LOADER",
        "_ICD",
        "_LAYER",
        "DLLOVERRIDES",
        "LD_",
        "DYLD_",
        "BASH_ENV",
        "PROMPT_COMMAND",
        "SHELLOPTS",
        "GCONV",
        "LOCPATH",
        "HOSTALIASES",
        "GLIBC_TUNABLES",
        "NODE_OPTIONS",
        "PYTHON",
        "PERL",
        "RUBY",
        "IFS",
        "TMPDIR",
    ];
    const ALLOWED_EXACT: &[&str] = &[
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_SESSION_TYPE",
        "DRI_PRIME",
        "GAMEMODERUN",
        "MANGOHUD",
        "MANGOHUD_CONFIG",
        "GALLIUM_HUD",
        "WINEFSYNC",
        "WINEESYNC",
        "WINEDEBUG",
    ];
    const ALLOWED_PREFIXES: &[&str] = &[
        "MESA_", "LIBGL_", "__GL_", "__GLX_", "__NV_", "RADV_", "AMD_", "DXVK_", "VKD3D_", "SDL_", "PROTON_",
    ];

    for (key, val) in overrides {
        if key.is_empty() || key.as_bytes()[0].is_ascii_digit() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(format!("Invalid environment variable name `{key}`"));
        }
        if val.contains('\0') {
            return Err(format!("Environment variable `{key}` contains a NUL byte"));
        }
        let upper = key.to_ascii_uppercase();
        if BLOCKED_SUBSTRINGS.iter().any(|sub| upper.contains(sub)) {
            return Err(format!("Disallowed environment variable override `{key}`"));
        }
        let allowed = ALLOWED_EXACT.contains(&key.as_str()) || ALLOWED_PREFIXES.iter().any(|p| key.starts_with(p));
        if !allowed {
            return Err(format!("Environment variable override `{key}` is not in the display/GPU allowlist"));
        }
    }
    Ok(())
}

pub fn execute_run(opts: &RunOptions) -> Result<RunResult, String> {
    validate_env_overrides(&opts.env)?;
    let env = HeadlessEnv::load()?;
    let col = env.resolve_collection(None)?;
    let target = env.patch_target_for(col);

    // 1. Lock ONLY on real mutation (never on dry_run, so sensing works while the GUI is open).
    let _lock = backup::maybe_acquire_collection_lock(&target.folder, !opts.dry_run).map_err(|e| format!("{e}"))?;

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

    let (exit_code, mut timed_out) = spawn_and_wait_with_timeout(&mut cmd, timeout, opts.mode == RunMode::Direct)?;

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
    const PROBE_KEYS: &[&str] = &["DISPLAY", "WAYLAND_DISPLAY", "DRI_PRIME", "LIBGL_ALWAYS_SOFTWARE"];
    let mut cmd = Command::new("glxinfo");
    cmd.arg("-B");
    for &key in PROBE_KEYS {
        if let Some(val) = overrides.get(key)
            && !val.chars().any(char::is_control)
        {
            cmd.env(key, val);
        }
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

fn spawn_and_wait_with_timeout(cmd: &mut Command, timeout: Duration, record_root_pid: bool) -> Result<(Option<i32>, bool), String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Failed to spawn process: {e}"))?;
    let pid = child.id();
    if record_root_pid {
        record_game_pids(&[pid]);
    }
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedPid {
    pid: u32,
    starttime: u64,
    comm: String,
}

#[derive(Debug, Clone)]
struct TargetProc {
    info: ProcessInfo,
    starttime: u64,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProcStatEntry {
    state: char,
    ppid: u32,
    starttime: u64,
    comm: String,
}

fn sanitize_comm(comm: &str) -> String {
    comm.replace(['\t', '\n', '\r'], " ")
}

#[cfg(target_os = "linux")]
fn read_proc_stat_info(proc_dir: &Path) -> Option<ProcStatEntry> {
    let stat = std::fs::read_to_string(proc_dir.join("stat")).ok()?;
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = sanitize_comm(&stat[open + 1..close]);
    let after = stat.get(close + 2..)?;
    let mut fields = after.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid = fields.next()?.parse::<u32>().ok()?;
    // /proc/<pid>/stat field 22 is starttime; after (comm) state=0, ppid=1, starttime=19.
    let starttime = fields.nth(17)?.parse::<u64>().ok()?;
    Some(ProcStatEntry { state, ppid, starttime, comm })
}

fn recorded_pid_for(pid: u32) -> Option<RecordedPid> {
    #[cfg(target_os = "linux")]
    {
        let proc_dir = PathBuf::from(format!("/proc/{pid}"));
        let entry = read_proc_stat_info(&proc_dir)?;
        Some(RecordedPid {
            pid,
            starttime: entry.starttime,
            comm: entry.comm,
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

fn game_pids_file() -> PathBuf {
    drukhal_core::platform::data_dir().join("locks").join("game.pids")
}

fn record_recorded_pids(entries: &[RecordedPid]) {
    let path = game_pids_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body: String = entries
        .iter()
        .map(|e| format!("{}\t{}\t{}\n", e.pid, e.starttime, sanitize_comm(&e.comm)))
        .collect();
    let _ = std::fs::write(path, body);
}

fn record_game_pids(pids: &[u32]) {
    let entries: Vec<RecordedPid> = pids.iter().filter_map(|&pid| recorded_pid_for(pid)).collect();
    if !entries.is_empty() {
        record_recorded_pids(&entries);
    }
}

#[cfg(target_os = "linux")]
fn read_recorded_game_pids() -> Vec<RecordedPid> {
    let Ok(raw) = std::fs::read_to_string(game_pids_file()) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let pid = parts.next()?.trim().parse::<u32>().ok().filter(|&p| p > 1)?;
            let starttime = parts.next()?.trim().parse::<u64>().ok()?;
            let comm = sanitize_comm(parts.next()?);
            if comm.is_empty() {
                return None;
            }
            Some(RecordedPid { pid, starttime, comm })
        })
        .collect()
}

fn clear_recorded_game_pids() {
    let _ = std::fs::remove_file(game_pids_file());
}

/// Terminates the recorded game PID tree plus any leftover `stellaris`, `dowser`,
/// `reaper`, or `CrashReporter` processes, then verifies via `/proc` scan.
pub fn kill_game() -> Result<KillResult, String> {
    #[cfg(not(target_os = "linux"))]
    {
        Err("game kill is only supported on Linux (/proc)".to_owned())
    }
    #[cfg(target_os = "linux")]
    {
        let recorded = read_recorded_game_pids();
        let res = kill_pid_tree_and_leftovers(&recorded, true);
        if !res.still_alive {
            clear_recorded_game_pids();
        }
        Ok(res)
    }
}

#[cfg(target_os = "linux")]
fn kill_pid_tree_and_leftovers(recorded_roots: &[RecordedPid], include_leftovers: bool) -> KillResult {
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

    #[cfg(target_os = "linux")]
    {
        for p in &targets {
            if is_target_alive(p) {
                let _ = Command::new("kill").args(["-TERM", &p.info.pid.to_string()]).status();
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !any_target_alive(&targets) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let remaining_alive: Vec<&TargetProc> = targets.iter().filter(|p| is_target_alive(p)).collect();
        if !remaining_alive.is_empty() {
            for p in remaining_alive {
                if is_target_alive(p) {
                    let _ = Command::new("kill").args(["-KILL", &p.info.pid.to_string()]).status();
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    // Verify with a fresh process scan and report what was actually reaped.
    let mut reaped = Vec::new();
    let mut survivors = Vec::new();
    for p in &targets {
        if is_target_alive(p) {
            survivors.push(p.info.clone());
        } else {
            reaped.push(p.info.clone());
        }
    }
    if include_leftovers {
        for leftover in find_leftover_game_processes() {
            if !survivors.iter().any(|s| s.pid == leftover.info.pid) {
                survivors.push(leftover.info);
            }
        }
    }

    let still_alive = !survivors.is_empty();
    KillResult {
        was_running: true,
        targeted: targets.into_iter().map(|t| t.info).collect(),
        reaped,
        survivors,
        still_alive,
    }
}

#[cfg(target_os = "linux")]
fn collect_targets(recorded_roots: &[RecordedPid], include_leftovers: bool) -> Vec<TargetProc> {
    let mut by_pid: BTreeMap<u32, TargetProc> = BTreeMap::new();
    for info in collect_descendant_tree(recorded_roots) {
        by_pid.insert(info.info.pid, info);
    }
    if include_leftovers {
        for info in find_leftover_game_processes() {
            by_pid.entry(info.info.pid).or_insert(info);
        }
    }
    // Kill children/newer PIDs before parents.
    let mut list: Vec<TargetProc> = by_pid.into_values().collect();
    list.sort_by_key(|a| std::cmp::Reverse(a.info.pid));
    list
}

#[cfg(target_os = "linux")]
fn collect_descendant_tree(roots: &[RecordedPid]) -> Vec<TargetProc> {
    if roots.is_empty() {
        return Vec::new();
    }
    let my_pid = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut procs: Vec<(u32, ProcStatEntry)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid <= 1 || pid == my_pid {
            continue;
        }
        if let Some(stat) = read_proc_stat_info(&entry.path()) {
            procs.push((pid, stat));
        }
    }

    let mut selected: BTreeMap<u32, TargetProc> = BTreeMap::new();
    let mut queue: Vec<u32> = Vec::new();
    for root in roots {
        if let Some((pid, stat)) = procs
            .iter()
            .find(|(p, s)| *p == root.pid && s.starttime == root.starttime && s.comm == root.comm && s.state != 'Z')
        {
            selected.insert(
                *pid,
                TargetProc {
                    info: ProcessInfo {
                        pid: *pid,
                        name: stat.comm.clone(),
                    },
                    starttime: stat.starttime,
                },
            );
            queue.push(*pid);
        }
    }
    while let Some(parent) = queue.pop() {
        for (pid, stat) in &procs {
            if stat.ppid == parent && stat.state != 'Z' && !selected.contains_key(pid) {
                selected.insert(
                    *pid,
                    TargetProc {
                        info: ProcessInfo {
                            pid: *pid,
                            name: stat.comm.clone(),
                        },
                        starttime: stat.starttime,
                    },
                );
                queue.push(*pid);
            }
        }
    }

    selected.into_values().collect()
}

fn find_leftover_game_processes() -> Vec<TargetProc> {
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
            let Some(stat) = read_proc_stat_info(&proc_dir) else {
                continue;
            };
            if stat.state == 'Z' {
                continue;
            }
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
                found.push(TargetProc {
                    info: ProcessInfo {
                        pid,
                        name: if comm.is_empty() { stat.comm } else { sanitize_comm(&comm) },
                    },
                    starttime: stat.starttime,
                });
            }
        }
        found.sort_by_key(|p| p.info.pid);
        found
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
fn is_target_alive(target: &TargetProc) -> bool {
    let proc_dir = Path::new("/proc").join(target.info.pid.to_string());
    let Some(stat) = read_proc_stat_info(&proc_dir) else {
        return false;
    };
    stat.state != 'Z' && stat.starttime == target.starttime
}

#[cfg(target_os = "linux")]
fn any_target_alive(list: &[TargetProc]) -> bool {
    list.iter().any(is_target_alive)
}

fn is_stellaris_or_dowser_alive() -> bool {
    let leftovers = find_leftover_game_processes();
    if !leftovers.is_empty() {
        let entries: Vec<RecordedPid> = leftovers
            .iter()
            .map(|p| RecordedPid {
                pid: p.info.pid,
                starttime: p.starttime,
                comm: p.info.name.clone(),
            })
            .collect();
        record_recorded_pids(&entries);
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
    fn validates_env_overrides_allowlist_and_blocks_loader_vars() {
        let mut ok = BTreeMap::new();
        ok.insert("MESA_SHADER_CACHE_DISABLE".to_owned(), "1".to_owned());
        ok.insert("DISPLAY".to_owned(), ":99".to_owned());
        ok.insert("PROTON_LOG".to_owned(), "1".to_owned());
        ok.insert("DXVK_HUD".to_owned(), "fps".to_owned());
        assert!(validate_env_overrides(&ok).is_ok());

        for bad in [
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "PATH",
            "BASH_ENV",
            "VK_ICD_FILENAMES",
            "LIBGL_DRIVERS_PATH",
            "MESA_LOADER_DRIVER_OVERRIDE",
            "WINEDLLOVERRIDES",
            "1BAD",
            "BAD-KEY",
            "",
        ] {
            let mut m = BTreeMap::new();
            m.insert(bad.to_owned(), "x".to_owned());
            assert!(validate_env_overrides(&m).is_err(), "expected `{bad}` to be rejected");
        }

        let mut nul = BTreeMap::new();
        nul.insert("DISPLAY".to_owned(), ":0\0bad".to_owned());
        assert!(validate_env_overrides(&nul).is_err());
    }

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
        let (code, timed_out) = spawn_and_wait_with_timeout(&mut cmd, Duration::from_millis(150), false).unwrap();
        assert!(timed_out);
        assert!(code.is_none());
    }

    #[test]
    fn fast_exit_returns_exit_code_without_timeout() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exit 7"]);
        let (code, timed_out) = spawn_and_wait_with_timeout(&mut cmd, Duration::from_secs(5), false).unwrap();
        assert!(!timed_out);
        assert_eq!(code, Some(7));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_proc_self_stat_with_valid_starttime() {
        let entry = read_proc_stat_info(Path::new("/proc/self")).unwrap();
        assert!(entry.starttime > 0);
        assert!(!entry.comm.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kill_pid_tree_ignores_mismatched_starttime_and_comm() {
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let recorded = recorded_pid_for(pid).unwrap();

        let wrong_start = RecordedPid {
            starttime: recorded.starttime + 1,
            ..recorded.clone()
        };
        let res_start = kill_pid_tree_and_leftovers(&[wrong_start], false);
        assert!(!res_start.was_running);
        assert!(res_start.targeted.is_empty());

        let wrong_comm = RecordedPid {
            comm: "unrelated-proc".to_owned(),
            ..recorded
        };
        let res_comm = kill_pid_tree_and_leftovers(&[wrong_comm], false);
        assert!(!res_comm.was_running);
        assert!(res_comm.targeted.is_empty());

        assert!(child.try_wait().unwrap().is_none(), "child should still be running");
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(target_os = "linux")]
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
        let recorded = recorded_pid_for(root_pid).unwrap();

        let res = kill_pid_tree_and_leftovers(&[recorded], false);
        let _ = child.wait();
        assert!(res.was_running);
        assert!(res.reaped.len() >= 2, "expected parent and child reaped, got {:?}", res.reaped);
        assert!(res.reaped.iter().any(|p| p.pid == root_pid));
        assert!(res.survivors.is_empty(), "unexpected survivors: {:?}", res.survivors);
        assert!(!res.still_alive);
    }
}
