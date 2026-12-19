//! Finding the installed game and launching it directly, bypassing the
//! Paradox launcher so it can't overwrite the load order we wrote.
//!
//! The executable and arguments come from the game's `launcher-settings.json`,
//! as Irony Mod Manager's `GameService` does
//! (MIT, © 2020 Mario, https://github.com/bcssov/IronyModManager).

use std::ffi::OsString;
use std::io;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde::Deserialize;

use super::steam::STELLARIS_APP_ID;

#[derive(Debug, Clone)]
pub struct GameInstall {
    pub dir: PathBuf,
    pub exe: PathBuf,
    pub args: Vec<String>,
    /// e.g. `v4.5.3`
    pub version: Option<String>,
    /// e.g. `Cygnus v4.5.3 (abcd)`
    pub display_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LauncherSettings {
    exe_path: String,
    #[serde(default)]
    exe_args: Vec<String>,
    raw_version: Option<String>,
    version: Option<String>,
}

/// Looks for Stellaris in each Steam library.
pub fn find(libraries: &[PathBuf]) -> Option<GameInstall> {
    libraries
        .iter()
        .map(|lib| lib.join("steamapps/common/Stellaris"))
        .find_map(|dir| read_install(&dir).ok())
}

/// The game at a chosen executable. Its arguments and version still come
/// from `launcher-settings.json` beside it, when there is one.
pub fn from_executable(exe: &Path) -> io::Result<GameInstall> {
    if !exe.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} not found", exe.display())));
    }
    let dir = exe.parent().unwrap_or(Path::new("/")).to_path_buf();
    let settings = std::fs::read_to_string(dir.join("launcher-settings.json"))
        .ok()
        .and_then(|src| serde_json::from_str::<LauncherSettings>(&src).ok());
    Ok(GameInstall {
        exe: exe.to_path_buf(),
        args: settings.as_ref().map(|s| s.exe_args.clone()).unwrap_or_default(),
        version: settings.as_ref().and_then(|s| s.raw_version.clone()),
        display_version: settings.and_then(|s| s.version),
        dir,
    })
}

fn read_install(dir: &Path) -> io::Result<GameInstall> {
    let src = std::fs::read_to_string(dir.join("launcher-settings.json"))?;
    let settings: LauncherSettings = serde_json::from_str(&src).map_err(io::Error::other)?;
    // Drops the `./` that `exePath` starts with.
    let exe: PathBuf = dir.join(&settings.exe_path).components().collect();
    if !exe.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} not found", exe.display())));
    }
    Ok(GameInstall {
        dir: dir.to_path_buf(),
        exe,
        args: settings.exe_args,
        version: settings.raw_version,
        display_version: settings.version,
    })
}

/// Extracts the leading release codename token from a display version string
/// such as `"Cetus v4.5.3 (abcd)"` or `"Cygnus 4.6.2"`.
pub fn extract_codename(display_version: &str) -> Option<&str> {
    for raw in display_version.split_whitespace() {
        let tok = raw.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | ':' | ';' | '-'));
        if tok.is_empty() {
            continue;
        }
        let low = tok.to_ascii_lowercase();
        if matches!(low.as_str(), "stellaris" | "version" | "patch" | "beta") {
            continue;
        }
        let mut chars = tok.chars();
        let Some(first) = chars.next() else { continue };
        if first.is_ascii_digit() || ((first == 'v' || first == 'V') && chars.next().is_some_and(|c| c.is_ascii_digit())) {
            continue;
        }
        if first.is_ascii_alphabetic() && tok.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Some(tok);
        }
    }
    None
}

impl GameInstall {
    /// Extracts the release codename (e.g. `"Cetus"` from `"Cetus v4.5.3 (abcd)"`).
    pub fn codename(&self) -> Option<&str> {
        extract_codename(self.display_version.as_deref()?)
    }

    /// Whether this install is the Windows build (`stellaris.exe`).
    pub fn is_windows_build(&self) -> bool {
        self.exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    }

    /// Starts the game and returns its process; wait on it to know when
    /// the game exits (and so it doesn't linger as a zombie). Steam must be
    /// running.
    /// `options.args` follow the launcher's; `options.env` and
    /// `options.wrapper` apply as in Steam's launch options.
    pub fn launch(&self, options: &LaunchOptions) -> io::Result<std::process::Child> {
        let flatpak = crate::platform::is_flatpak();
        let display_env = if flatpak { host_display_env() } else { Vec::new() };
        if flatpak {
            let names: Vec<&str> = display_env.iter().map(|(name, _)| name.as_str()).collect();
            crate::diagnostics::log!("game", "Forwarding host display variables: {}", names.join(", "));
        }
        self.launch_command(options, flatpak, &display_env).spawn()
    }

    /// `display_env` is forwarded only in the Flatpak, before `options.env`
    /// so the player's own variables win.
    fn launch_command(&self, options: &LaunchOptions, flatpak: bool, display_env: &[(String, String)]) -> Command {
        let mut env = vec![
            ("SteamAppId".to_owned(), STELLARIS_APP_ID.to_string()),
            ("SteamGameId".to_owned(), STELLARIS_APP_ID.to_string()),
        ];
        if flatpak {
            env.extend(display_env.iter().cloned());
        }
        env.extend(options.env.iter().cloned());

        if flatpak {
            let mut dir_arg = OsString::from("--directory=");
            dir_arg.push(&self.dir);
            let mut cmd = Command::new("flatpak-spawn");
            cmd.arg("--host").arg(dir_arg);
            for (name, value) in &env {
                cmd.arg(format!("--env={name}={value}"));
            }
            cmd.args(&options.wrapper).arg(&self.exe).args(&self.args).args(&options.args);
            return cmd;
        }
        let mut cmd = match options.wrapper.split_first() {
            Some((program, rest)) => {
                let mut cmd = Command::new(program);
                cmd.args(rest).arg(&self.exe);
                cmd
            }
            None => Command::new(&self.exe),
        };
        cmd.args(&self.args).args(&options.args).current_dir(&self.dir).envs(env);
        cmd
    }
}

const DISPLAY_VARS: [&str; 5] = ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "XDG_SESSION_TYPE", "XDG_CURRENT_DESKTOP"];

/// The host session's display variables. A process started through
/// `flatpak-spawn --host` inherits the host's `flatpak-session-helper`
/// environment, which can predate the compositor exporting these.
/// The sandbox's own `DISPLAY` is remapped and never valid on the host.
pub fn host_display_env() -> Vec<(String, String)> {
    parse_show_environment(&query_host_environment(Duration::from_secs(2)).unwrap_or_default())
}

fn query_host_environment(timeout: Duration) -> Option<String> {
    let mut child = Command::new("flatpak-spawn")
        .args(["--host", "systemctl", "--user", "show-environment"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        let _ = tx.send(text);
    });
    let text = rx.recv_timeout(timeout);
    if text.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    status.success().then_some(text.ok()?)
}

/// The display variables in `systemctl show-environment` output
/// (`KEY=value` lines; values with special characters are `$'...'`-quoted).
pub fn parse_show_environment(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once('=')?;
            if !DISPLAY_VARS.contains(&name) {
                return None;
            }
            let value = match value.strip_prefix("$'").and_then(|v| v.strip_suffix('\'')) {
                Some(quoted) => unescape_c(quoted),
                None => value.to_owned(),
            };
            (!value.is_empty()).then(|| (name.to_owned(), value))
        })
        .collect()
}

fn unescape_c(s: &str) -> String {
    let mut bytes = Vec::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0; 4];
            bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('n') => bytes.push(b'\n'),
            Some('t') => bytes.push(b'\t'),
            Some('r') => bytes.push(b'\r'),
            Some('x') => {
                let hex: String = std::iter::from_fn(|| chars.next_if(char::is_ascii_hexdigit)).take(2).collect();
                bytes.push(u8::from_str_radix(&hex, 16).unwrap_or(b'?'));
            }
            Some(d @ '0'..='7') => {
                let mut oct = d.to_string();
                while oct.len() < 3 {
                    match chars.next_if(|c| ('0'..='7').contains(c)) {
                        Some(c) => oct.push(c),
                        None => break,
                    }
                }
                bytes.push(u8::from_str_radix(&oct, 8).unwrap_or(b'?'));
            }
            Some(other) => {
                let mut buf = [0; 4];
                bytes.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
            }
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The game's argument to continue the last save.
pub const CONTINUE: &str = "--continuelastsave";

/// The game launch options from Preferences, in Steam's syntax:
/// `[NAME=value ...] [wrapper args ...] %command% [game args ...]`.
///
/// Without `%command%` every token is a game argument, so a plain
/// `-debug` keeps working. With it, leading `NAME=value` tokens are
/// environment variables, the rest before it is a wrapper command the game
/// runs under (e.g. `prime-run`), and the rest after it are game arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    pub env: Vec<(String, String)>,
    pub wrapper: Vec<String>,
    pub args: Vec<String>,
}

const COMMAND_PLACEHOLDER: &str = "%command%";

impl LaunchOptions {
    /// Splits `text` the way the platform's shell would, then reads Steam's
    /// syntax from the tokens.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut tokens = split_args(text)?;
        let Some(at) = tokens.iter().position(|t| t == COMMAND_PLACEHOLDER) else {
            return Ok(Self {
                args: tokens,
                ..Self::default()
            });
        };
        let args = tokens.split_off(at + 1);
        tokens.pop();
        let env_len = tokens.iter().take_while(|t| env_assignment(t).is_some()).count();
        let wrapper = tokens.split_off(env_len);
        let env = tokens.iter().filter_map(|t| env_assignment(t)).collect();
        Ok(Self { env, wrapper, args })
    }
}

fn env_assignment(token: &str) -> Option<(String, String)> {
    let (name, value) = token.split_once('=')?;
    let mut chars = name.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then(|| (name.to_owned(), value.to_owned()))
}

fn split_args(text: &str) -> Result<Vec<String>, String> {
    #[cfg(not(windows))]
    {
        shlex::split(text).ok_or_else(|| "a quote isn't closed".to_owned())
    }
    #[cfg(windows)]
    {
        Ok(windows_args(text))
    }
}

/// Splits `text` the way Windows hands a command line to a program
/// (`CommandLineToArgvW`): whitespace separates arguments, quotes group
/// them, and backslashes are literal except before a quote.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut count = 1;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    count += 1;
                }
                if chars.peek() == Some(&'"') {
                    // 2n backslashes leave n and let the quote group;
                    // 2n+1 leave n and make a literal quote.
                    current.extend(std::iter::repeat_n('\\', count / 2));
                    if count % 2 == 1 {
                        current.push('"');
                        chars.next();
                    }
                } else {
                    current.extend(std::iter::repeat_n('\\', count));
                }
                started = true;
            }
            '"' => {
                started = true;
                if quoted && chars.peek() == Some(&'"') {
                    // Two quotes inside a quoted argument mean one.
                    current.push('"');
                    chars.next();
                } else {
                    quoted = !quoted;
                }
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn keeps_windows_paths_whole() {
        assert_eq!(windows_args(r"C:\dir\file -debug"), ["C:\\dir\\file", "-debug"]);
        assert_eq!(windows_args(r#""C:\Program Files\Steam" -x"#), [r"C:\Program Files\Steam", "-x"]);
        assert_eq!(windows_args(r#"pa\"th "" "a""b""#), ["pa\"th", "", "a\"b"]);
    }

    #[test]
    fn reads_launcher_settings() {
        let lib = std::env::temp_dir().join(format!("drukhal-game-{}", std::process::id()));
        let dir = lib.join("steamapps/common/Stellaris");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stellaris"), "").unwrap();
        std::fs::write(
            dir.join("launcher-settings.json"),
            r#"{ "gameId": "stellaris", "rawVersion": "v4.5.3", "exePath": "./stellaris", "exeArgs": [ "-gdpr-compliant" ]
                ,"alternativeExecutables": [] }"#,
        )
        .unwrap();

        let game = find(&[PathBuf::from("/nonexistent"), lib.clone()]).unwrap();
        assert_eq!(game.exe, dir.join("./stellaris"));
        assert_eq!(game.args, ["-gdpr-compliant"]);
        assert_eq!(game.version.as_deref(), Some("v4.5.3"));

        let chosen = from_executable(&dir.join("stellaris")).unwrap();
        assert_eq!(
            (chosen.dir, chosen.args, chosen.version.as_deref()),
            (dir.clone(), vec!["-gdpr-compliant".to_owned()], Some("v4.5.3"))
        );
        assert!(from_executable(&dir.join("missing")).is_err());

        std::fs::remove_dir_all(lib).unwrap();
    }

    #[test]
    fn launch_command_builds_native_and_flatpak() {
        let game = GameInstall {
            dir: PathBuf::from("/games/Stellaris"),
            exe: PathBuf::from("/games/Stellaris/stellaris"),
            args: vec!["-gdpr-compliant".to_owned()],
            version: None,
            display_version: None,
        };
        let options = LaunchOptions {
            args: vec!["--continuelastsave".to_owned()],
            ..LaunchOptions::default()
        };

        let native = game.launch_command(&options, false, &[]);
        assert_eq!(native.get_program(), "/games/Stellaris/stellaris");
        assert_eq!(native.get_current_dir(), Some(Path::new("/games/Stellaris")));
        let native_args: Vec<_> = native.get_args().collect();
        assert_eq!(native_args, ["-gdpr-compliant", "--continuelastsave"]);

        let flatpak = game.launch_command(&options, true, &[]);
        assert_eq!(flatpak.get_program(), "flatpak-spawn");
        let flatpak_args: Vec<_> = flatpak.get_args().collect();
        assert_eq!(
            flatpak_args,
            [
                "--host",
                "--directory=/games/Stellaris",
                "--env=SteamAppId=281990",
                "--env=SteamGameId=281990",
                "/games/Stellaris/stellaris",
                "-gdpr-compliant",
                "--continuelastsave",
            ]
        );
    }

    #[test]
    fn flatpak_launch_forwards_display_env_before_user_env() {
        let game = GameInstall {
            dir: PathBuf::from("/games/Stellaris"),
            exe: PathBuf::from("/games/Stellaris/stellaris"),
            args: vec![],
            version: None,
            display_version: None,
        };
        let options = LaunchOptions::parse("MY_VAR=1 %command%").unwrap();
        let display = vec![("DISPLAY".to_owned(), ":0".to_owned()), ("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned())];

        let flatpak = game.launch_command(&options, true, &display);
        let args: Vec<_> = flatpak.get_args().collect();
        assert_eq!(
            args,
            [
                "--host",
                "--directory=/games/Stellaris",
                "--env=SteamAppId=281990",
                "--env=SteamGameId=281990",
                "--env=DISPLAY=:0",
                "--env=WAYLAND_DISPLAY=wayland-1",
                "--env=MY_VAR=1",
                "/games/Stellaris/stellaris",
            ]
        );

        let native = game.launch_command(&options, false, &display);
        assert!(native.get_envs().all(|(name, _)| name != "DISPLAY"));
    }

    #[test]
    fn show_environment_keeps_only_display_variables() {
        let output = "PATH=/usr/bin\nDISPLAY=:0\nWAYLAND_DISPLAY=wayland-1\nXDG_SESSION_TYPE=wayland\nXDG_CURRENT_DESKTOP=niri\nnot a variable\nXAUTHORITY=\n";
        assert_eq!(
            parse_show_environment(output),
            [
                ("DISPLAY".to_owned(), ":0".to_owned()),
                ("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned()),
                ("XDG_SESSION_TYPE".to_owned(), "wayland".to_owned()),
                ("XDG_CURRENT_DESKTOP".to_owned(), "niri".to_owned()),
            ]
        );
    }

    #[test]
    fn show_environment_decodes_dollar_quoted_values() {
        let output = "XAUTHORITY=$'/run/user/1000/caf\\xc3\\xa9 x\\'y\\\\z'\nXDG_CURRENT_DESKTOP=$'a\\nb'\n";
        assert_eq!(
            parse_show_environment(output),
            [
                ("XAUTHORITY".to_owned(), "/run/user/1000/café x'y\\z".to_owned()),
                ("XDG_CURRENT_DESKTOP".to_owned(), "a\nb".to_owned()),
            ]
        );
    }

    #[test]
    fn show_environment_decodes_octal_escapes() {
        assert_eq!(
            parse_show_environment("XDG_CURRENT_DESKTOP=$'caf\\303\\251'\n"),
            [("XDG_CURRENT_DESKTOP".to_owned(), "café".to_owned())]
        );
    }

    #[test]
    fn show_environment_without_display_variables_is_empty() {
        assert_eq!(parse_show_environment("HOME=/home/a\n=\njunk"), []);
        assert_eq!(parse_show_environment(""), []);
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn plain_launch_options_are_all_game_arguments() {
        let options = LaunchOptions::parse("-debug FOO=bar").unwrap();
        assert_eq!(
            options,
            LaunchOptions {
                args: strings(&["-debug", "FOO=bar"]),
                ..LaunchOptions::default()
            }
        );
    }

    #[test]
    fn steam_launch_options_split_env_wrapper_and_args() {
        let env_only = LaunchOptions::parse("__NV_PRIME_RENDER_OFFLOAD=1 %command% -debug").unwrap();
        assert_eq!(
            env_only,
            LaunchOptions {
                env: vec![("__NV_PRIME_RENDER_OFFLOAD".to_owned(), "1".to_owned())],
                wrapper: vec![],
                args: strings(&["-debug"]),
            }
        );

        let wrapper = LaunchOptions::parse("gamemoderun mangohud --dlsym %command% -debug -x").unwrap();
        assert_eq!(wrapper.env, []);
        assert_eq!(wrapper.wrapper, ["gamemoderun", "mangohud", "--dlsym"]);
        assert_eq!(wrapper.args, ["-debug", "-x"]);

        let both = LaunchOptions::parse("A=1 B='two words' prime-run %command%").unwrap();
        assert_eq!(both.env, [("A".to_owned(), "1".to_owned()), ("B".to_owned(), "two words".to_owned())]);
        assert_eq!(both.wrapper, ["prime-run"]);
        assert_eq!(both.args, Vec::<String>::new());
    }

    #[test]
    fn extracts_game_codename_from_display_version() {
        assert_eq!(extract_codename("Cetus v4.5.3 (abcd)"), Some("Cetus"));
        assert_eq!(extract_codename("Stellaris Cygnus 4.6.2"), Some("Cygnus"));
        assert_eq!(extract_codename("v4.6.2"), None);
    }

    #[test]
    fn launch_command_applies_env_and_wrapper() {
        let game = GameInstall {
            dir: PathBuf::from("/games/Stellaris"),
            exe: PathBuf::from("/games/Stellaris/stellaris"),
            args: vec!["-gdpr-compliant".to_owned()],
            version: None,
            display_version: None,
        };
        let options = LaunchOptions::parse("MY_VAR=1 prime-run -v %command% -debug").unwrap();

        let native = game.launch_command(&options, false, &[]);
        assert_eq!(native.get_program(), "prime-run");
        let native_args: Vec<_> = native.get_args().collect();
        assert_eq!(native_args, ["-v", "/games/Stellaris/stellaris", "-gdpr-compliant", "-debug"]);
        let envs: Vec<_> = native.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("MY_VAR"), Some(OsStr::new("1")))));
        assert!(envs.contains(&(OsStr::new("SteamAppId"), Some(OsStr::new("281990")))));

        let flatpak = game.launch_command(&options, true, &[]);
        assert_eq!(flatpak.get_program(), "flatpak-spawn");
        let flatpak_args: Vec<_> = flatpak.get_args().collect();
        assert_eq!(
            flatpak_args,
            [
                "--host",
                "--directory=/games/Stellaris",
                "--env=SteamAppId=281990",
                "--env=SteamGameId=281990",
                "--env=MY_VAR=1",
                "prime-run",
                "-v",
                "/games/Stellaris/stellaris",
                "-gdpr-compliant",
                "-debug",
            ]
        );
    }
}
