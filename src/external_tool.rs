//! The configured external merge tool, run off the UI thread.
//!
//! The command, both versions and the base game's version are copied into an
//! owned [`Request`] so a blocking task can write them to temporary files,
//! start the tool and wait for it (see `drukhal_core::merge::external`). The
//! text it saved comes back for the conflict editor to validate and show,
//! ready for the user to save.

use iced::Task;

use drukhal_core::merge::external::{self, Side};

/// Everything the tool needs, owned so it can cross to a blocking thread.
pub struct Request {
    pub command: String,
    pub left_label: String,
    pub left_text: String,
    pub right_label: String,
    pub right_text: String,
    pub base: Option<String>,
}

/// The program a command starts, without its path, for messages ("meld").
pub fn name(command: &str) -> String {
    let first = command
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_matches(['\'', '"']);
    std::path::Path::new(first)
        .file_name()
        .map_or_else(|| first.to_owned(), |name| name.to_string_lossy().into_owned())
}

/// Starts the tool and waits for it without blocking the interface. `None`
/// means the tool was closed without saving anything.
pub fn run(request: Request) -> Task<Result<Option<String>, String>> {
    Task::perform(
        async move {
            let Request {
                command,
                left_label,
                left_text,
                right_label,
                right_text,
                base,
            } = request;
            tokio::task::spawn_blocking(move || {
                external::run(
                    &command,
                    Side {
                        label: &left_label,
                        text: &left_text,
                    },
                    Side {
                        label: &right_label,
                        text: &right_text,
                    },
                    base.as_deref(),
                )
            })
            .await
        },
        |result| result.unwrap_or_else(|_| Err(t!("The merge tool failed"))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_program_without_its_path_or_quotes() {
        assert_eq!(name("  /usr/bin/meld --auto-merge {left}"), "meld");
        assert_eq!(name("'my tool' {output}"), "my");
        assert_eq!(name("   "), "");
    }
}
