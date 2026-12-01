//! Updating a package-manager install: the command that does it, and a
//! terminal to show it running in. The package manager is never run without
//! a terminal the user can see and answer.

use std::ffi::OsString;
use std::path::PathBuf;

/// AUR helpers, in the order they are preferred.
const AUR_HELPERS: [&str; 2] = ["paru", "yay"];
/// Terminals tried when `$TERMINAL` names none that exists.
const TERMINALS: [&str; 8] = ["kitty", "foot", "alacritty", "wezterm", "ghostty", "gnome-terminal", "konsole", "xterm"];

/// The command that updates the AUR package `package`, with the first AUR
/// helper `exists` knows of; `None` when there is none.
pub fn aur_command(package: &str, exists: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let helper = AUR_HELPERS.into_iter().find(|h| exists(h))?;
    Some(vec![helper.to_owned(), "-Syu".to_owned(), package.to_owned()])
}

/// [`aur_command`] with the helpers installed here.
pub fn installed_aur_command(package: &str) -> Option<Vec<String>> {
    aur_command(package, |program| crate::platform::find_program(program).is_some())
}

/// The command as one line to show and copy.
pub fn display(command: &[String]) -> String {
    shlex::try_join(command.iter().map(String::as_str)).unwrap_or_else(|_| command.join(" "))
}

/// The terminal to use: `$TERMINAL` if it exists, else the first common one
/// that does.
pub fn find_terminal(env: Option<&str>, exists: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let preferred = env.and_then(|e| shlex::split(e)?.into_iter().next());
    preferred
        .into_iter()
        .chain(TERMINALS.iter().map(|t| (*t).to_owned()))
        .find_map(|name| exists(&name))
}

/// The arguments that make `terminal` run `script` in a shell. Terminals
/// differ in how they are told what to run.
pub fn terminal_args(terminal: &str, script: &str) -> Vec<String> {
    let name = terminal.rsplit('/').next().unwrap_or(terminal);
    let mut args: Vec<String> = match name {
        "gnome-terminal" => vec!["--".into()],
        "wezterm" => vec!["start".into(), "--".into()],
        _ => vec!["-e".into()],
    };
    args.extend(["sh".into(), "-c".into(), script.into()]);
    args
}

/// Runs `command` in a terminal window, which stays open until Enter is
/// pressed so its result can be read.
pub fn run_in_terminal(command: &[String]) -> Result<(), String> {
    let terminal = find_terminal(std::env::var("TERMINAL").ok().as_deref(), crate::platform::find_program)
        .ok_or_else(|| t!("No terminal was found. Copy the command and run it yourself"))?;
    let script = format!("{}; printf '\\nPress Enter to close. '; read _", display(command));
    let args: Vec<OsString> = terminal_args(&terminal.to_string_lossy(), &script).into_iter().map(OsString::from).collect();
    crate::diagnostics::log!("update", "Running “{}” in {}", display(command), terminal.display());
    crate::platform::spawn_detached(&terminal, &args).map_err(|e| tf!("Could not open a terminal: {error}", error = e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_paru_and_falls_back_to_yay() {
        assert_eq!(aur_command("drukhal-manager-git", |_| true).unwrap(), ["paru", "-Syu", "drukhal-manager-git"]);
        assert_eq!(
            aur_command("drukhal-manager-git", |h| h == "yay").unwrap(),
            ["yay", "-Syu", "drukhal-manager-git"]
        );
        assert!(aur_command("drukhal-manager-git", |_| false).is_none());
    }

    #[test]
    fn the_terminal_variable_wins_when_it_exists() {
        let exists = |name: &str| (name == "st" || name == "kitty").then(|| PathBuf::from(format!("/bin/{name}")));
        assert_eq!(find_terminal(Some("st -f mono"), exists), Some(PathBuf::from("/bin/st")));
        assert_eq!(find_terminal(Some("missing"), exists), Some(PathBuf::from("/bin/kitty")));
        assert_eq!(find_terminal(None, |_| None), None);
    }

    #[test]
    fn each_terminal_is_told_what_to_run_its_own_way() {
        assert_eq!(terminal_args("/usr/bin/kitty", "echo hi"), ["-e", "sh", "-c", "echo hi"]);
        assert_eq!(terminal_args("gnome-terminal", "echo hi"), ["--", "sh", "-c", "echo hi"]);
        assert_eq!(terminal_args("wezterm", "echo hi"), ["start", "--", "sh", "-c", "echo hi"]);
    }

    #[test]
    fn the_command_is_shown_as_one_line() {
        assert_eq!(
            display(&["paru".into(), "-Syu".into(), "drukhal-manager-git".into()]),
            "paru -Syu drukhal-manager-git"
        );
    }
}
