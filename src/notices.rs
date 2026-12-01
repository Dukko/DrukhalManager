//! What the status line has said, kept to read again from the bell in the
//! header, newest first. The same message said again moves to the top,
//! counted.

use std::time::{Duration, Instant};

/// How many notices are kept; older ones drop off.
const KEPT: usize = 100;

pub struct Entry {
    /// Names the entry however the list changes while a button waits to be clicked.
    pub id: u64,
    pub text: String,
    pub error: bool,
    pub at: Instant,
    /// How many times it was said; repeats are folded into one entry.
    pub count: u32,
}

#[derive(Default)]
pub struct History {
    entries: Vec<Entry>,
    /// Said since the list was last opened.
    unseen: usize,
    next_id: u64,
}

impl History {
    pub fn push(&mut self, text: &str, error: bool, now: Instant) {
        if text.trim().is_empty() {
            return;
        }
        let count = match self.entries.iter().position(|e| e.text == text) {
            Some(at) => self.entries.remove(at).count + 1,
            None => 1,
        };
        self.next_id += 1;
        self.entries.insert(
            0,
            Entry {
                id: self.next_id,
                text: text.to_owned(),
                error,
                at: now,
                count,
            },
        );
        self.entries.truncate(KEPT);
        self.unseen += 1;
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn unseen(&self) -> usize {
        self.unseen.min(self.entries.len())
    }

    pub fn mark_seen(&mut self) {
        self.unseen = 0;
    }

    pub fn dismiss(&mut self, id: u64) {
        self.entries.retain(|e| e.id != id);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.unseen = 0;
    }
}

/// How long ago a notice was said: "Just now", "5 min ago", "3 h ago".
pub fn age(elapsed: Duration) -> String {
    let minutes = elapsed.as_secs() / 60;
    match minutes {
        0 => t!("Just now"),
        1..=59 => tf!("{minutes} min ago", minutes = minutes),
        _ => tf!("{hours} h ago", hours = minutes / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saying_the_same_thing_again_moves_it_to_the_top_counted() {
        let mut history = History::default();
        let now = Instant::now();

        history.push("Saved", false, now);
        history.push("Could not save", true, now);
        history.push("Saved", false, now);

        let texts: Vec<(&str, u32)> = history.entries().iter().map(|e| (e.text.as_str(), e.count)).collect();
        assert_eq!(texts, vec![("Saved", 2), ("Could not save", 1)]);
    }

    #[test]
    fn only_the_newest_hundred_are_kept() {
        let mut history = History::default();
        let now = Instant::now();

        for n in 0..150 {
            history.push(&format!("notice {n}"), false, now);
        }

        assert_eq!(history.entries().len(), 100);
        assert_eq!(history.entries()[0].text, "notice 149");
        assert_eq!(history.entries()[99].text, "notice 50");
    }

    #[test]
    fn dismissing_names_the_entry_not_its_place_in_the_list() {
        let mut history = History::default();
        let now = Instant::now();
        history.push("first", false, now);
        history.push("second", false, now);
        let first = history.entries()[1].id;

        history.push("third", false, now);
        history.dismiss(first);

        let texts: Vec<&str> = history.entries().iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["third", "second"]);
    }

    #[test]
    fn blank_notices_are_not_kept() {
        let mut history = History::default();

        history.push("  ", false, Instant::now());

        assert!(history.entries().is_empty());
        assert_eq!(history.unseen(), 0);
    }

    #[test]
    fn opening_the_list_marks_everything_seen() {
        let mut history = History::default();
        history.push("one", false, Instant::now());
        history.push("two", true, Instant::now());
        assert_eq!(history.unseen(), 2);

        history.mark_seen();

        assert_eq!(history.unseen(), 0);
    }

    #[test]
    fn ages_read_as_minutes_then_hours() {
        assert_eq!(age(Duration::from_secs(30)), "Just now");
        assert_eq!(age(Duration::from_secs(5 * 60 + 10)), "5 min ago");
        assert_eq!(age(Duration::from_secs(3 * 3600 + 120)), "3 h ago");
    }
}
