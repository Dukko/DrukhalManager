//! Following a game session started from here until it ends, so the errors
//! it logged and the save it made can be looked at afterwards. The Flatpak
//! can't wait on a game Steam starts, so the files are what's watched either
//! way: the game rewrites its logs as it starts, `settings.txt` as it quits,
//! and leaves a folder in `crashes` when it crashes.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use drukhal_core::mods::saves::Played;
use drukhal_core::paradox::session::{self, Ended};
use iced::Subscription;

use crate::Message;

/// A session that was started, and what to remember about it when it ends.
#[derive(Debug, Clone)]
pub struct Watch {
    /// When the game was started, before its logs were rewritten.
    pub started: SystemTime,
    /// The load order it was started with.
    pub played: Played,
    /// A crash hunt's test rather than the campaign being played.
    pub hunt: bool,
}

/// How long to wait for a game that never shows up (the launch was
/// cancelled, or Steam asked first and it wasn't answered).
const GIVE_UP: Duration = Duration::from_secs(30 * 60);

/// How often the session's files are looked at.
const EVERY: Duration = Duration::from_secs(2);

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    started: SystemTime,
    hunt: bool,
    user_dir: PathBuf,
}

/// Watches the session in `watch` until it ends; nothing while there's none.
pub fn subscription(watch: Option<Watch>, user_dir: &Path) -> Subscription<Message> {
    let Some(watch) = watch else { return Subscription::none() };
    let key = Key {
        started: watch.started,
        hunt: watch.hunt,
        user_dir: user_dir.to_path_buf(),
    };
    Subscription::run_with(key, |key| {
        let (started, user_dir) = (key.started, key.user_dir.clone());
        iced::stream::channel(4, async move |mut out: iced::futures::channel::mpsc::Sender<Message>| {
            let mut running = false;
            loop {
                tokio::time::sleep(EVERY).await;
                if !running {
                    if session::started(&user_dir, started) {
                        running = true;
                    } else if started.elapsed().unwrap_or_default() > GIVE_UP {
                        let _ = out.try_send(Message::SessionGaveUp);
                        return;
                    }
                    continue;
                }
                if let Some(how) = session::ended(&user_dir, started) {
                    let _ = out.try_send(Message::SessionEnded {
                        crashed: how == Ended::Crashed,
                    });
                    return;
                }
            }
        })
    })
}
