//! Steam Workshop metadata signals: delisted items (`result == 9`), author
//! deprecation warnings, and description/title version confirmations.
//!
//! Adapted from Codex: Stellaris `validate/rules.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::paradox::workshop::ItemMeta;

/// Cache entry lifetime: 3 days in seconds.
pub const CACHE_TTL_SECS: u64 = 3 * 24 * 60 * 60;

/// Derived compatibility and deprecation signals for one Workshop item.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Signal {
    pub delisted: bool,
    pub author_warning: Option<String>,
    pub confirmed_for_game: Option<String>,
    pub time_updated: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedEntry {
    fetched_at: u64,
    meta: ItemMeta,
}

/// On-disk cache of public Workshop item metadata stored under `platform::cache_dir()`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cache {
    #[serde(default)]
    entries: HashMap<u64, CachedEntry>,
}

impl Cache {
    pub fn path() -> PathBuf {
        crate::platform::cache_dir().join("workshop-signals.json")
    }

    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec(self).map_err(io::Error::other)?;
        std::fs::write(&tmp, bytes)?;
        crate::platform::rename(&tmp, path)
    }

    /// Returns Workshop ids missing from cache or older than [`CACHE_TTL_SECS`].
    pub fn stale_ids(&self, ids: &[u64], now: u64) -> Vec<u64> {
        ids.iter()
            .copied()
            .filter(|id| self.entries.get(id).is_none_or(|e| now.saturating_sub(e.fetched_at) >= CACHE_TTL_SECS))
            .collect()
    }

    /// Inserts or refreshes fetched metadata entries timestamped at `now`.
    pub fn update(&mut self, fetched: HashMap<u64, ItemMeta>, now: u64) {
        for (id, meta) in fetched {
            self.entries.insert(id, CachedEntry { fetched_at: now, meta });
        }
    }

    /// Evaluates signals for every cached item against the installed game version/codename.
    pub fn signals_for(&self, game_version: Option<&str>, game_codename: Option<&str>) -> HashMap<u64, Signal> {
        self.entries
            .iter()
            .map(|(&id, entry)| (id, analyze(&entry.meta, game_version, game_codename)))
            .collect()
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find_word_ci(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    let h = haystack.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = h[from..].find(&n) {
        let start = from + rel;
        let end = start + n.len();
        let before_ok = start == 0 || !is_word_byte(h.as_bytes()[start - 1]);
        let after_ok = end == h.len() || !is_word_byte(h.as_bytes()[end]);
        if before_ok && after_ok {
            return Some((start, end));
        }
        from = start + 1;
    }
    None
}

fn snippet(text: &str, start: usize, end: usize) -> String {
    let mut lo = start.saturating_sub(32);
    while lo > 0 && !text.is_char_boundary(lo) {
        lo -= 1;
    }
    let mut hi = (end + 32).min(text.len());
    while hi < text.len() && !text.is_char_boundary(hi) {
        hi += 1;
    }
    let compact = text[lo..hi].split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    if lo > 0 {
        out.push_str("...");
    }
    out.push_str(&compact);
    if hi < text.len() {
        out.push_str("...");
    }
    out
}

fn preceded_by_negation(text: &str, start: usize) -> bool {
    let prefix = text[..start].to_ascii_lowercase();
    let trimmed = prefix.trim_end();
    trimmed.ends_with("not") || trimmed.ends_with("no") || trimmed.ends_with("never")
}

fn find_title_warning(title: &str) -> Option<String> {
    for kw in ["obsolete", "discontinued", "abandoned", "do not use"] {
        if let Some((s, e)) = find_word_ci(title, kw)
            && !preceded_by_negation(title, s)
        {
            return Some(snippet(title, s, e));
        }
    }
    None
}

fn find_desc_warning(desc: &str) -> Option<String> {
    for phrase in [
        "this mod is obsolete",
        "this mod is discontinued",
        "this mod is abandoned",
        "no longer maintained",
        "no longer supported",
        "no longer updated",
        "deprecated - use",
        "deprecated — use",
        "deprecated: use",
        "replaced by",
    ] {
        if let Some((s, e)) = find_word_ci(desc, phrase) {
            if phrase == "replaced by" && preceded_by_negation(desc, s) {
                continue;
            }
            return Some(snippet(desc, s, e));
        }
    }
    if let Some((s, e)) = find_word_ci(desc, "this mod is broken") {
        let after = desc[e..].trim_start().to_ascii_lowercase();
        if !after.starts_with("down") && !after.starts_with("up") && !after.starts_with("into") {
            return Some(snippet(desc, s, e));
        }
    }
    None
}

fn major_minor(version: &str) -> Option<(String, String)> {
    let stripped = version.trim().trim_start_matches(['v', 'V']);
    let mut parts = stripped.split('.');
    let major = parts.next()?.trim();
    let minor = parts.next()?.trim();
    if major.chars().all(|c| c.is_ascii_digit()) && !major.is_empty() && minor.chars().all(|c| c.is_ascii_digit()) && !minor.is_empty() {
        Some((major.to_owned(), minor.to_owned()))
    } else {
        None
    }
}

fn find_version_token(text: &str, major: &str, minor: &str) -> Option<String> {
    let needle = format!("{major}.{minor}");
    let mut from = 0usize;
    while let Some(rel) = text[from..].find(&needle) {
        let start = from + rel;
        let end = start + needle.len();
        let before_ok = start == 0 || !(text.as_bytes()[start - 1].is_ascii_digit() || text.as_bytes()[start - 1] == b'.');
        let after_ok = end == text.len() || !text.as_bytes()[end].is_ascii_digit();
        if before_ok && after_ok {
            return Some(needle);
        }
        from = start + 1;
    }
    None
}

/// Evaluates delisted, author deprecation, and version confirmation signals
/// from one Workshop item's public metadata.
pub fn analyze(meta: &ItemMeta, game_version: Option<&str>, game_codename: Option<&str>) -> Signal {
    let delisted = meta.result == 9;
    let author_warning = if delisted {
        None
    } else {
        find_title_warning(&meta.title).or_else(|| find_desc_warning(&meta.description))
    };

    let confirmed_for_game = if delisted {
        None
    } else {
        let ver_hit = game_version
            .and_then(major_minor)
            .and_then(|(maj, min)| find_version_token(&meta.description, &maj, &min).or_else(|| find_version_token(&meta.title, &maj, &min)));
        ver_hit.or_else(|| {
            let codename = game_codename?.trim();
            if codename.is_empty() {
                return None;
            }
            find_word_ci(&meta.description, codename)
                .or_else(|| find_word_ci(&meta.title, codename))
                .map(|_| codename.to_owned())
        })
    };

    Signal {
        delisted,
        author_warning,
        confirmed_for_game,
        time_updated: meta.time_updated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(result: u32, title: &str, desc: &str) -> ItemMeta {
        ItemMeta {
            result,
            title: title.to_owned(),
            description: desc.to_owned(),
            time_updated: 1_700_000_000,
        }
    }

    #[test]
    fn detects_delisted_and_author_warnings_with_false_positive_guards() {
        let d = analyze(&meta(9, "", ""), Some("v4.6.2"), Some("Cetus"));
        assert!(d.delisted);
        assert!(d.author_warning.is_none());

        let ob = analyze(&meta(1, "[OBSOLETE] Old UI", "Updated for 4.6"), Some("v4.6.2"), Some("Cetus"));
        assert!(!ob.delisted);
        assert!(ob.author_warning.as_deref().unwrap().contains("OBSOLETE"));

        let desc_warn = analyze(&meta(1, "Nice Mod", "This mod is no longer maintained by the author."), Some("v4.6.2"), None);
        assert!(desc_warn.author_warning.as_deref().unwrap().contains("no longer maintained"));

        let ok = analyze(
            &meta(1, "Not Abandoned Mod", "This mod is broken down into modules and replaces vanilla fleets."),
            Some("v4.6.2"),
            Some("Cetus"),
        );
        assert!(ok.author_warning.is_none(), "{:?}", ok.author_warning);
    }

    #[test]
    fn confirms_by_major_minor_or_codename() {
        let by_ver = analyze(&meta(1, "Test", "Works cleanly with Stellaris 4.6.1!"), Some("v4.6.2"), Some("Cetus"));
        assert_eq!(by_ver.confirmed_for_game.as_deref(), Some("4.6"));

        let no_partial = analyze(&meta(1, "Test", "Version 14.6 or 4.60 noted."), Some("v4.6.2"), None);
        assert!(no_partial.confirmed_for_game.is_none());

        let by_code = analyze(&meta(1, "Test", "Updated for the Cetus patch."), Some("v4.6.2"), Some("Cetus"));
        assert_eq!(by_code.confirmed_for_game.as_deref(), Some("Cetus"));
    }

    #[test]
    fn cache_round_trips_and_tracks_ttl() {
        let path = std::env::temp_dir().join(format!("drukhal-ws-sig-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut cache = Cache::default();
        assert_eq!(cache.stale_ids(&[10, 20], 1_000), vec![10, 20]);
        cache.update(HashMap::from([(10, meta(1, "A", "For 4.6"))]), 1_000);
        cache.save(&path).unwrap();

        let loaded = Cache::load(&path);
        assert_eq!(loaded.stale_ids(&[10, 20], 1_000 + CACHE_TTL_SECS - 1), vec![20]);
        assert_eq!(loaded.stale_ids(&[10, 20], 1_000 + CACHE_TTL_SECS), vec![10, 20]);
        let sigs = loaded.signals_for(Some("v4.6.2"), None);
        assert_eq!(sigs[&10].confirmed_for_game.as_deref(), Some("4.6"));
        let _ = std::fs::remove_file(&path);
    }
}
