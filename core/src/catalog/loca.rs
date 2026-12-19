//! Localisation resolver for the Game Encyclopedia catalog, matching Stellaris
//! ordinary/replace precedence and expanding `$ref$` substitutions.
//!
//! Adapted from Codex: Stellaris `catalog/loca.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::merge::conflicts;

/// Strips Stellaris `§X` color codes, `['a', 'b']` concept markers, and `£icon£`
/// tags for readable display.
pub fn format_loca_text(text: &str) -> String {
    let unescaped = text.replace("\\\"", "\"").replace("\\n", "\n");
    let mut out = String::with_capacity(unescaped.len());
    let mut chars = unescaped.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '§' {
            // Skip the single formatting code byte (`!`, `G`, `H`, `Y`, ...).
            let _ = chars.next();
            continue;
        }
        if ch == '£' {
            let mut icon = String::new();
            let mut closed = false;
            for next in chars.by_ref() {
                if next == '£' {
                    closed = true;
                    break;
                }
                icon.push(next);
            }
            if closed {
                out.push('[');
                out.push_str(&icon);
                out.push(']');
            } else {
                out.push('£');
                out.push_str(&icon);
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// In-memory localisation table keyed by localisation string id.
#[derive(Debug, Clone, Default)]
pub struct LocaMap {
    raw: HashMap<String, String>,
    lower_index: HashMap<String, String>,
}

impl LocaMap {
    pub fn from_raw(raw: HashMap<String, String>) -> Self {
        let lower_index = raw.keys().map(|k| (k.to_ascii_lowercase(), k.clone())).collect();
        Self { raw, lower_index }
    }

    pub fn insert(&mut self, key: String, val: String) {
        self.lower_index.insert(key.to_ascii_lowercase(), key.clone());
        self.raw.insert(key, val);
    }

    pub fn len(&self) -> usize {
        self.raw.len()
    }

    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub fn get_raw(&self, key: &str) -> Option<&str> {
        self.raw
            .get(key)
            .or_else(|| self.lower_index.get(&key.to_ascii_lowercase()).and_then(|k| self.raw.get(k)))
            .map(String::as_str)
    }

    /// Resolves `key` recursively expanding `$ref$` tokens (capped at `max_depth`,
    /// cycle-safe) and formatting markup for display.
    pub fn resolve(&self, key: &str, max_depth: usize) -> Option<String> {
        let raw = self.raw.get(key)?;
        let mut visited = HashSet::from([key.to_owned()]);
        let expanded = self.expand(raw, max_depth, &mut visited);
        Some(format_loca_text(&expanded))
    }

    fn expand(&self, text: &str, depth: usize, visited: &mut HashSet<String>) -> String {
        if depth == 0 || !text.contains('$') {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'$'
                && let Some(rel_end) = text[i + 1..].find('$')
            {
                let end = i + 1 + rel_end;
                let inner = &text[i + 1..end];
                let ref_key = inner.split_once('|').map_or(inner, |(k, _)| k);
                if !ref_key.is_empty()
                    && !visited.contains(ref_key)
                    && let Some(val) = self.raw.get(ref_key)
                {
                    visited.insert(ref_key.to_owned());
                    out.push_str(&self.expand(val, depth - 1, visited));
                    visited.remove(ref_key);
                    i = end + 1;
                    continue;
                }
                out.push_str(&text[i..=end]);
                i = end + 1;
                continue;
            }
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    /// Resolves display `(name, description)` for an object using category-aware
    /// key fallbacks.
    pub fn resolve_entity(&self, folder: &str, id: &str) -> (String, String) {
        let cat = folder.trim_matches('/').to_ascii_lowercase();
        let mut name_keys: Vec<String> = Vec::new();
        let mut desc_keys: Vec<String> = Vec::new();

        if cat == "common/edicts" || cat.starts_with("common/edicts/") {
            name_keys.extend([format!("edict_{id}"), format!("edict_{id}_name"), id.to_owned(), format!("{id}_name")]);
            desc_keys.extend([
                format!("edict_{id}_desc"),
                format!("edict_{id}_effect"),
                format!("{id}_desc"),
                format!("{id}_effect"),
            ]);
        } else if cat == "common/traditions" || cat.starts_with("common/traditions/") {
            name_keys.extend([id.to_owned(), format!("{id}_name")]);
            desc_keys.extend([format!("{id}_desc"), format!("{id}_delayed"), format!("{id}_effects"), format!("{id}_effect")]);
        } else {
            name_keys.extend([id.to_owned(), format!("{id}_name")]);
            desc_keys.extend([format!("{id}_desc"), format!("{id}_effect")]);
        }

        let name = name_keys.iter().find_map(|k| self.resolve(k, 6)).unwrap_or_else(|| humanize_id(id));
        let desc = desc_keys.iter().find_map(|k| self.resolve(k, 6)).unwrap_or_default();
        (name, desc)
    }
}

fn humanize_id(id: &str) -> String {
    id.split('_')
        .filter(|p| !p.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_yml_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (key, rest) = trimmed.split_once(':')?;
    if key.is_empty() || key.contains([' ', '\t', '"']) {
        return None;
    }
    let quote_start = rest.find('"')?;
    let val_slice = &rest[quote_start + 1..];
    // Find the last `"` on the line (handling escaped quotes inside the value).
    let mut last_quote = None;
    let bytes = val_slice.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            last_quote = Some(i);
        }
        i += 1;
    }
    let end = last_quote?;
    Some((key.to_owned(), val_slice[..end].to_owned()))
}

fn parse_yml_into(text: &str, target_lang_header: &str, check_header: bool, map: &mut LocaMap) {
    if check_header {
        let mut saw_header = false;
        for line in text.lines() {
            let t = line.trim_start_matches('\u{feff}').trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            if t.ends_with(':') && !t.contains([' ', '\t']) {
                if !t.eq_ignore_ascii_case(target_lang_header) {
                    return;
                }
                saw_header = true;
                break;
            }
        }
        if !saw_header {
            return;
        }
    }
    for line in text.lines() {
        if let Some((k, v)) = parse_yml_line(line) {
            map.insert(k, v);
        }
    }
}

/// Builds a [`LocaMap`] from active `(layer_index, root, relpath)` localisation
/// files in Stellaris precedence order: ordinary files (smallest stem wins,
/// applied descending) followed by `localisation/replace/` (largest stem wins,
/// applied ascending).
pub fn build_loca_map(active_yml: &[(usize, &Path, String)], language: &str) -> LocaMap {
    let lang = language.trim().trim_start_matches("l_").to_ascii_lowercase();
    let lang = if lang.is_empty() { "english".to_owned() } else { lang };
    let lang_dir = format!("localisation/{lang}/");
    let suffix = format!("_l_{lang}.yml");
    let header = format!("l_{lang}:");

    let mut ordinary: Vec<(usize, &Path, &str)> = Vec::new();
    let mut replace: Vec<(usize, &Path, &str, bool)> = Vec::new();

    for (layer, root, rel) in active_yml {
        let lc = rel.replace('\\', "/").to_ascii_lowercase();
        if !lc.ends_with(".yml") {
            continue;
        }
        if lc.starts_with(&lang_dir) {
            ordinary.push((*layer, *root, rel.as_str()));
        } else if lc.starts_with("localisation/replace/") {
            if lc.ends_with(&suffix) {
                replace.push((*layer, *root, rel.as_str(), false));
            } else if !lc.contains("_l_") {
                replace.push((*layer, *root, rel.as_str(), true));
            }
        }
    }

    // Ordinary: smallest filename wins -> apply descending so winner runs last.
    ordinary.sort_by(|a, b| conflicts::file_stem(b.2).cmp(conflicts::file_stem(a.2)).then_with(|| a.0.cmp(&b.0)));
    // Replace: largest filename wins -> apply ascending so winner runs last.
    replace.sort_by(|a, b| conflicts::file_stem(a.2).cmp(conflicts::file_stem(b.2)).then_with(|| a.0.cmp(&b.0)));

    let mut map = LocaMap::default();
    for (_, root, rel) in ordinary {
        if let Ok(bytes) = std::fs::read(root.join(rel)) {
            let text = String::from_utf8_lossy(&bytes);
            parse_yml_into(&text, &header, false, &mut map);
        }
    }
    for (_, root, rel, check_header) in replace {
        if let Ok(bytes) = std::fs::read(root.join(rel)) {
            let text = String::from_utf8_lossy(&bytes);
            parse_yml_into(&text, &header, check_header, &mut map);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "drukhal-loca-{name}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn expands_refs_strips_color_codes_and_respects_replace_override() {
        let tmp = TempDir::new("loca");
        let base = tmp.path().join("base");
        let m1 = tmp.path().join("m1");
        let write = |root: &Path, rel: &str, body: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        write(
            &base,
            "localisation/english/00_base_l_english.yml",
            "l_english:\n inner:0 \"§GLasers§!\"\n tech_a:0 \"Advanced $inner$\"\n cyc_a:0 \"$cyc_b$\"\n cyc_b:0 \"$cyc_a$\"\n",
        );
        write(
            &m1,
            "localisation/replace/zzz_override_l_english.yml",
            "l_english:\n tech_a:0 \"§YReplaced $inner$§!\"\n",
        );
        let files = vec![
            (0usize, base.as_path(), "localisation/english/00_base_l_english.yml".to_owned()),
            (1usize, m1.as_path(), "localisation/replace/zzz_override_l_english.yml".to_owned()),
        ];
        let map = build_loca_map(&files, "english");
        assert_eq!(map.resolve("tech_a", 6).as_deref(), Some("Replaced Lasers"));
        // Cycle guard terminates without overflowing.
        assert!(map.resolve("cyc_a", 6).is_some());
    }
}
