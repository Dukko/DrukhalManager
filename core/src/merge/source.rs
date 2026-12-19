//! Cutting a single object's definition out of a mod's (or the game's) files,
//! with its original comments and formatting.
//! Transitive `@var` extraction and collision detection are adapted from
//! Codex: Stellaris (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::paradox::script::{self, Entry, Value};

/// One version of an object, as written in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The mod's name, or "Vanilla".
    pub label: String,
    pub file: String,
    pub text: String,
}

/// The substring of `key` that must appear in a file defining it.
pub fn key_token(key: &str) -> &str {
    let check = key.rsplit(':').next().unwrap_or(key);
    check.split_once(" → ").map_or(check, |(from, _)| from)
}

/// Whether `src` could define `key`, without parsing it. A define is keyed by
/// `BLOCK.KEY`, so both parts have to appear.
pub fn may_define(category: &str, key: &str, src: &str) -> bool {
    if crate::merge::conflicts::is_defines(category) {
        let (block, define) = key.split_once('.').unwrap_or((key, ""));
        src.contains(block) && src.contains(define)
    } else {
        src.contains(key_token(key))
    }
}

/// The defines in `src`, by `BLOCK.KEY`, each as a `BLOCK = { KEY = value }`
/// definition that can be shown and saved on its own. The last definition of
/// a key in the file wins, as in the game.
pub fn define_index(src: &str) -> Result<HashMap<String, String>, script::ParseError> {
    let top = script::parse_with_spans(src)?;
    let vars: Vec<(&str, &str)> = top
        .iter()
        .filter_map(|(entry, range)| match entry {
            Entry::Assign { key, .. } if key.starts_with('@') => Some((key.as_str(), &src[range.clone()])),
            _ => None,
        })
        .collect();
    let mut found = HashMap::new();
    for (entry, range) in &top {
        let Entry::Assign {
            key: block,
            value: Value::Block(_),
            ..
        } = entry
        else {
            continue;
        };
        let text = &src[range.clone()];
        let (Some(open), Some(close)) = (first_open_brace(text), text.rfind('}')) else {
            continue;
        };
        if close <= open {
            continue;
        }
        let inner = &text[open + 1..close];
        let children = script::parse_with_spans(inner)?;
        for (child, child_range) in children {
            let Entry::Assign { key: define, .. } = child else {
                continue;
            };
            if define.starts_with('@') {
                continue;
            }
            let child_text = &inner[child_range];
            let mut definition = String::new();
            for var_text in collect_referenced_vars(&vars, child_text) {
                definition.push_str(var_text);
                definition.push('\n');
            }
            definition.push_str(block);
            definition.push_str(" = {\n\t");
            definition.push_str(child_text.trim_end());
            definition.push_str("\n}");
            found.insert(format!("{block}.{define}"), definition);
        }
    }
    Ok(found)
}

/// The first `{` in `text` that isn't inside a `#` comment.
fn first_open_brace(text: &str) -> Option<usize> {
    let mut comment = false;
    for (i, byte) in text.bytes().enumerate() {
        match byte {
            b'#' if !comment => comment = true,
            b'\n' => comment = false,
            b'{' if !comment => return Some(i),
            _ => {}
        }
    }
    None
}

/// Finds the definition of `key` in `src`. For script objects this includes
/// any file-local `@variables` the definition uses, since it can't be moved
/// to another file without them.
pub fn extract(category: &str, key: &str, src: &str) -> Option<String> {
    if category == "localisation" {
        return localisation_line(key, src);
    }
    if !may_define(category, key, src) {
        return None;
    }
    if crate::merge::conflicts::is_defines(category) {
        return define_index(src).ok()?.remove(key);
    }
    let entries = script::parse_with_spans(src).ok()?;
    extract_parsed(category, key, src, &entries)
}

/// As [`extract`], from `src` already parsed into `entries`, so one parse
/// can serve many lookups.
pub fn extract_parsed(category: &str, key: &str, src: &str, entries: &[(Entry, std::ops::Range<usize>)]) -> Option<String> {
    if category == "localisation" {
        return localisation_line(key, src);
    }
    if crate::merge::conflicts::is_defines(category) {
        return define_index(src).ok()?.remove(key);
    }
    let found = entries
        .iter()
        .find(|(entry, _)| crate::merge::conflicts::object_key_for_entry(category, entry).as_deref() == Some(key))?;
    let text = &src[found.1.clone()];
    let vars: Vec<(&str, &str)> = entries
        .iter()
        .filter_map(|(entry, range)| match entry {
            Entry::Assign { key: var, .. } if var.starts_with('@') && var != key => Some((var.as_str(), &src[range.clone()])),
            _ => None,
        })
        .collect();
    let mut parts = collect_referenced_vars(&vars, text);
    parts.push(text);
    Some(parts.join("\n"))
}

/// The key and text (as [`extract`] cuts it) of the top-level object in
/// `src` whose definition covers 1-based `line`. Events are keyed by `id`.
/// `None` for localisation, `@variable` lines, `namespace`, lines between
/// objects, or a file that doesn't parse.
#[cfg(test)]
pub fn object_at(category: &str, src: &str, line: usize) -> Option<(String, String)> {
    if category == "localisation" || line == 0 {
        return None;
    }
    let entries = script::parse_with_spans(src).ok()?;
    object_at_parsed(category, src, &entries, line)
}

/// As [`object_at`], from `src` already parsed into `entries`.
fn object_at_parsed(category: &str, src: &str, entries: &[(Entry, Range<usize>)], line: usize) -> Option<(String, String)> {
    if category == "localisation" || line == 0 {
        return None;
    }
    if crate::merge::conflicts::is_defines(category) {
        return define_at(src, line);
    }
    let start = if line == 1 { 0 } else { src.match_indices('\n').nth(line - 2)?.0 + 1 };
    let end = src[start..].find('\n').map_or(src.len(), |i| start + i);
    let (entry, _) = entries.iter().find(|(_, range)| range.start <= end && range.end > start)?;
    let key = crate::merge::conflicts::object_key_for_entry(category, entry)?;
    let text = extract_parsed(category, &key, src, entries)?;
    Some((key, text))
}

/// The define covering `line` in a file, as [`object_at`] finds it.
fn define_at(src: &str, line: usize) -> Option<(String, String)> {
    if src.lines().nth(line.checked_sub(1)?)?.trim().starts_with('}') {
        return None;
    }
    let nodes = script::parse_lines(src).ok()?;
    let mut index = define_index(src).ok()?;
    for (i, node) in nodes.iter().enumerate() {
        let Some(block) = node.key.as_deref() else {
            continue;
        };
        let Some(kids) = &node.kids else {
            continue;
        };
        let block_end = nodes.get(i + 1).map_or(usize::MAX, |next| next.line.saturating_sub(1));
        if line < node.line || line > block_end {
            continue;
        }
        for (j, kid) in kids.iter().enumerate() {
            let Some(define) = kid.key.as_deref() else {
                continue;
            };
            let end = kids.get(j + 1).map_or(block_end, |next| next.line.saturating_sub(1));
            if line >= kid.line && line <= end {
                let key = format!("{block}.{define}");
                return index.remove(&key).map(|text| (key, text));
            }
        }
    }
    None
}

/// Every object `src` defines, as [`extract`] would cut each one out, by
/// key. Parses the file once, for looking up many objects in it.
pub fn index(category: &str, src: &str) -> HashMap<String, String> {
    let mut found = HashMap::new();
    if category == "localisation" {
        let mut current = "";
        for line in src.lines() {
            let line = line.trim_start_matches('\u{feff}');
            let trimmed = line.trim();
            let code = super::validate::localisation_without_comment(line).trim();
            if code.is_empty() {
                continue;
            }
            if !line.starts_with([' ', '\t']) && code.ends_with(':') {
                let header = code.trim_end_matches(':');
                current = if super::conflicts::is_language_header(header) { header } else { "" };
                continue;
            }
            if !current.is_empty()
                && let Some((key, _)) = code.split_once(':')
                && !key.is_empty()
                && !key.contains([' ', '"'])
            {
                found.entry(format!("{current}:{key}")).or_insert_with(|| trimmed.to_owned());
            }
        }
        return found;
    }
    if crate::merge::conflicts::is_defines(category) {
        return define_index(src).unwrap_or_default();
    }
    let Ok(entries) = script::parse_with_spans(src) else {
        return found;
    };
    let variables: Vec<(&str, &str)> = entries
        .iter()
        .filter_map(|(entry, range)| match entry {
            Entry::Assign { key, .. } if key.starts_with('@') => Some((key.as_str(), &src[range.clone()])),
            _ => None,
        })
        .collect();
    for (entry, range) in &entries {
        let Some(name) = crate::merge::conflicts::object_key_for_entry(category, entry) else {
            continue;
        };
        if found.contains_key(&name) {
            continue;
        }
        let text = &src[range.clone()];
        let vars: Vec<(&str, &str)> = variables.iter().copied().filter(|(var, _)| *var != name).collect();
        let mut parts = collect_referenced_vars(&vars, text);
        parts.push(text);
        found.insert(name, parts.join("\n"));
    }
    found
}

/// Calls `f` with each wanted `language:key` entry in a localisation file
/// and its line, without allocating for the rest.
fn localisation_lines(src: &str, wanted: &std::collections::HashSet<&str>, mut f: impl FnMut(String, &str)) {
    let mut current = "";
    let mut buffer = String::new();
    for line in src.lines() {
        let line = line.trim_start_matches('\u{feff}');
        let trimmed = line.trim();
        let code = super::validate::localisation_without_comment(line).trim();
        if code.is_empty() {
            continue;
        }
        if !line.starts_with([' ', '\t']) && code.ends_with(':') {
            let header = code.trim_end_matches(':');
            current = if super::conflicts::is_language_header(header) { header } else { "" };
            continue;
        }
        if !current.is_empty()
            && let Some((key, _)) = code.split_once(':')
            && !key.is_empty()
            && !key.contains([' ', '"'])
        {
            buffer.clear();
            buffer.push_str(current);
            buffer.push(':');
            buffer.push_str(key);
            if wanted.contains(buffer.as_str()) {
                f(buffer.clone(), trimmed);
            }
        }
    }
}

fn uses_variable(text: &str, var: &str) -> bool {
    text.match_indices(var).any(|(i, _)| {
        let after = text[i + var.len()..].chars().next();
        !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// Follows `@var` references transitively across `vars` (cycle-safe) and
/// returns the needed definitions in their original file order.
pub fn collect_referenced_vars<'a>(vars: &[(&'a str, &'a str)], text: &str) -> Vec<&'a str> {
    if vars.is_empty() {
        return Vec::new();
    }
    let mut by_name: HashMap<&str, Vec<&str>> = HashMap::new();
    for &(name, def) in vars {
        by_name.entry(name).or_default().push(def);
    }
    let mut needed: HashSet<&str> = HashSet::new();
    let mut queue: VecDeque<&str> = VecDeque::new();
    for &(name, _) in vars {
        if uses_variable(text, name) && needed.insert(name) {
            queue.push_back(name);
        }
    }
    while let Some(cur) = queue.pop_front() {
        let Some(defs) = by_name.get(cur) else { continue };
        for def in defs {
            let rhs = def.split_once('=').map_or(*def, |(_, r)| r);
            for &(name, _) in vars {
                if uses_variable(rhs, name) && needed.insert(name) {
                    queue.push_back(name);
                }
            }
        }
    }
    vars.iter().filter(|(name, _)| needed.contains(name)).map(|(_, def)| *def).collect()
}

/// A local `@var` defined with different values in two files being merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarCollision {
    pub name: String,
    pub left_value: String,
    pub right_value: String,
}

fn top_level_var_values(file_text: &str) -> HashMap<String, String> {
    let Ok(entries) = script::parse_with_spans(file_text) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (entry, range) in entries {
        if let Entry::Assign { key, .. } = entry
            && key.starts_with('@')
        {
            let raw = &file_text[range];
            if let Some((_, val)) = raw.split_once('=') {
                out.insert(key, val.trim().to_owned());
            }
        }
    }
    out
}

fn referenced_var_map(file_text: &str, block_text: &str) -> HashMap<String, String> {
    let Ok(entries) = script::parse_with_spans(file_text) else {
        return HashMap::new();
    };
    let vars: Vec<(&str, &str)> = entries
        .iter()
        .filter_map(|(entry, range)| match entry {
            Entry::Assign { key, .. } if key.starts_with('@') => Some((key.as_str(), &file_text[range.clone()])),
            _ => None,
        })
        .collect();
    let values = top_level_var_values(file_text);
    collect_referenced_vars(&vars, block_text)
        .into_iter()
        .filter_map(|def| {
            let name = def.split_once('=')?.0.trim();
            Some((name.to_owned(), values.get(name)?.clone()))
        })
        .collect()
}

/// Compares top-level `@var` definitions transitively referenced by
/// `left_block` and `right_block`, reporting any variable whose values differ.
pub fn var_collisions(left_file: &str, left_block: &str, right_file: &str, right_block: &str) -> Vec<VarCollision> {
    let left_vars = referenced_var_map(left_file, left_block);
    let right_vars = referenced_var_map(right_file, right_block);
    let mut collisions: Vec<VarCollision> = left_vars
        .iter()
        .filter_map(|(name, lval)| {
            let rval = right_vars.get(name)?;
            (lval != rval).then(|| VarCollision {
                name: name.clone(),
                left_value: lval.clone(),
                right_value: rval.clone(),
            })
        })
        .collect();
    collisions.sort_by(|a, b| a.name.cmp(&b.name));
    collisions
}

/// `key` is `l_english:some_key`, as produced by the conflict scan.
fn localisation_line(key: &str, src: &str) -> Option<String> {
    let (language, key) = key.split_once(':')?;
    let mut current = "";
    for line in src.lines() {
        let line = line.trim_start_matches('\u{feff}');
        let trimmed = line.trim();
        let code = super::validate::localisation_without_comment(line).trim();
        if code.is_empty() {
            continue;
        }
        if !line.starts_with([' ', '\t']) && code.ends_with(':') {
            let header = code.trim_end_matches(':');
            current = if super::conflicts::is_language_header(header) { header } else { "" };
            continue;
        }
        if current == language && code.split_once(':').is_some_and(|(k, _)| k == key) {
            return Some(trimmed.to_owned());
        }
    }
    None
}

/// The base game's files for `category`, in the order they're searched.
pub fn vanilla_files(game_dir: &Path, category: &str) -> Vec<std::path::PathBuf> {
    let (dir, recursive, extension) = match category {
        "localisation" => (game_dir.join("localisation"), true, "yml"),
        _ => (game_dir.join(category), false, "txt"),
    };
    let mut files = Vec::new();
    collect(&dir, recursive, extension, &mut files);
    files.sort();
    files
}

/// A file's top-level entries with their byte ranges.
type Parsed = Vec<(Entry, Range<usize>)>;

/// Whether `part` is a Windows drive prefix: a letter and a colon, as
/// in `C:`, which points at another drive than the one it is joined to.
fn is_drive_prefix(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Whether `part` is a name a file may have: neither empty, nor `.` or
/// `..`, nor one that starts with a colon, which no relative name may.
fn is_name(part: &str) -> bool {
    !part.is_empty() && part != "." && part != ".." && !part.starts_with(':')
}

/// Whether `file` names a path that stays inside the folder it is joined
/// to: no absolute path, no `..`, no empty component, no drive prefix,
/// whichever separator it uses. The same rule the patch's own paths
/// follow.
///
/// A colon is legal in a name — the game ships files that carry one —
/// so only a drive prefix is refused. A drive prefix means another
/// drive, and Windows only reads one at the start of a path: `C:` names
/// that drive and `C:x` is relative to it. A colon further along names
/// an ordinary file, so `localisation/x:y` stays inside the folder.
pub fn is_inside(file: &str) -> bool {
    let mut parts = file.split(['/', '\\']);
    let Some(first) = parts.next() else { return false };
    // The start of the path: `C:`, `C:x`, `C:/x` and `C:\x` all name
    // another drive.
    if !is_name(first) || is_drive_prefix(first) {
        return false;
    }
    // Further along, a drive prefix is a name no file can have.
    parts.all(|part| is_name(part) && !(is_drive_prefix(part) && part.len() == 2))
}

/// The path `file` names inside `root`, if it stays inside it.
///
/// A path that climbs out is refused outright. One that does not is
/// checked against the folder it points at, so a symlink leading out of
/// the mod cannot be followed either. `root` that doesn't exist yet
/// leaves the path as it is: there is nothing to escape.
pub fn contained(root: &Path, file: &str) -> Option<PathBuf> {
    if !is_inside(file) {
        return None;
    }
    let path = root.join(file);
    // The folder itself may be a symlink (a mod folder often is), so it
    // is resolved before the file's own path is compared with it.
    let Ok(base) = std::fs::canonicalize(root) else { return Some(path) };
    let Ok(target) = std::fs::canonicalize(&path) else { return Some(path) };
    target.starts_with(&base).then_some(path)
}

/// Source files read during one pass (a freshness check, a scan step),
/// each read and parsed at most once, since many objects come from the
/// same game and mod files.
#[derive(Default)]
pub struct Files {
    texts: RefCell<HashMap<PathBuf, Option<Rc<String>>>>,
    parsed: RefCell<HashMap<PathBuf, Option<Rc<Parsed>>>>,
}

impl Files {
    /// The file's text, read as UTF-8 with bad bytes replaced; `None` if
    /// it can't be read or the path would leave `root`.
    pub fn text(&self, root: &Path, file: &str) -> Option<Rc<String>> {
        let path = contained(root, file)?;
        if let Some(text) = self.texts.borrow().get(&path) {
            return text.clone();
        }
        let text = std::fs::read(&path).ok().map(|b| Rc::new(String::from_utf8_lossy(&b).into_owned()));
        self.texts.borrow_mut().insert(path, text.clone());
        text
    }

    /// The file's text and its top-level entries, parsed once; `None` if
    /// it can't be read or doesn't parse.
    fn parsed(&self, root: &Path, file: &str) -> Option<(Rc<String>, Rc<Parsed>)> {
        let text = self.text(root, file)?;
        let path = root.join(file);
        let cached = self.parsed.borrow().get(&path).cloned();
        let entries = match cached {
            Some(entries) => entries,
            None => {
                let entries = script::parse_with_spans(&text).ok().map(Rc::new);
                self.parsed.borrow_mut().insert(path, entries.clone());
                entries
            }
        }?;
        Some((text, entries))
    }

    /// The object's definition in the file, as [`extract`] finds it, but
    /// parsing each file only once.
    pub fn object(&self, root: &Path, file: &str, category: &str, key: &str) -> Option<String> {
        if category == "localisation" {
            return extract_parsed(category, key, &self.text(root, file)?, &[]);
        }
        // As `extract` does: files that can't define it aren't parsed.
        if !may_define(category, key, &self.text(root, file)?) {
            return None;
        }
        let (text, entries) = self.parsed(root, file)?;
        extract_parsed(category, key, &text, &entries)
    }

    /// The object covering `line` in the file, as [`object_at`] finds it,
    /// but parsing each file only once.
    pub fn object_at(&self, root: &Path, file: &str, category: &str, line: usize) -> Option<(String, String)> {
        if category == "localisation" || line == 0 {
            return None;
        }
        let (text, entries) = self.parsed(root, file)?;
        object_at_parsed(category, &text, &entries, line)
    }
}

/// The base game's definition of the object, if it has one.
pub fn vanilla(game_dir: &Path, category: &str, key: &str) -> Option<Source> {
    vanilla_files(game_dir, category).into_iter().find_map(|path| {
        let src = String::from_utf8_lossy(&std::fs::read(&path).ok()?).into_owned();
        let text = extract(category, key, &src)?;
        let file = crate::platform::game_path(path.strip_prefix(game_dir).ok()?);
        Some(Source {
            label: "Vanilla".into(),
            file,
            text,
        })
    })
}

/// The base game's definitions of several objects in one category, reading
/// each game file once. Missing ones are left out.
pub fn vanilla_many(game_dir: &Path, category: &str, keys: &[String]) -> std::collections::HashMap<String, Source> {
    let (dir, recursive, extension) = match category {
        "localisation" => (game_dir.join("localisation"), true, "yml"),
        _ => (game_dir.join(category), false, "txt"),
    };
    let mut files = Vec::new();
    collect(&dir, recursive, extension, &mut files);
    files.sort();
    if category == "localisation" {
        // Only the languages asked for; the game ships a dozen.
        let languages: std::collections::HashSet<String> = keys.iter().filter_map(|k| Some(format!("{}.yml", k.split_once(':')?.0))).collect();
        files.retain(|f| {
            f.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                languages
                    .iter()
                    .any(|l| name == l || name.strip_suffix(l.as_str()).is_some_and(|prefix| prefix.ends_with('_')))
            })
        });
    }
    let wanted: std::collections::HashSet<&str> = keys.iter().map(String::as_str).collect();
    let mut found = HashMap::new();
    for path in files {
        if found.len() == wanted.len() {
            break;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let src = String::from_utf8_lossy(&bytes);
        let Some(file) = path.strip_prefix(game_dir).ok().map(crate::platform::game_path) else {
            continue;
        };
        if category == "localisation" {
            localisation_lines(&src, &wanted, |key, line| {
                found.entry(key).or_insert_with(|| Source {
                    label: "Vanilla".into(),
                    file: file.clone(),
                    text: line.to_owned(),
                });
            });
            continue;
        }
        // Parsing is the slow part: skip files that can't define any of them.
        let remaining: Vec<&&str> = wanted.iter().filter(|k| !found.contains_key(**k)).collect();
        if remaining.len() <= 64 && !remaining.iter().any(|k| src.contains(key_token(k))) {
            continue;
        }
        for (key, text) in index(category, &src) {
            // The first file defining it wins, as with `vanilla`.
            if wanted.contains(key.as_str()) && !found.contains_key(&key) {
                found.insert(
                    key,
                    Source {
                        label: "Vanilla".into(),
                        file: file.clone(),
                        text,
                    },
                );
            }
        }
    }
    found
}

fn collect(dir: &Path, recursive: bool, extension: &str, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if recursive {
                collect(&path, recursive, extension, out);
            }
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            if super::conflicts::PATHS_CASE_SENSITIVE {
                e == extension
            } else {
                e.eq_ignore_ascii_case(extension)
            }
        }) {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_objects_with_their_variables() {
        let src = "@cost = 10\n@unused = 1\n@cost_extra = 2\n# Lab\nbuilding_lab = {\n\tcost = @cost # cheap\n}\nbuilding_other = { cost = @unused }";
        assert_eq!(
            extract("common/buildings", "building_lab", src).unwrap(),
            "@cost = 10\nbuilding_lab = {\n\tcost = @cost # cheap\n}"
        );
        assert_eq!(extract("common/buildings", "building_missing", src), None);
    }

    #[test]
    fn extracts_events_by_id() {
        let src = "namespace = ns\ncountry_event = { id = ns.1 }\nship_event = {\n\tid = ns.2\n\tis_triggered_only = yes\n}";
        assert_eq!(
            extract("events", "ns.2", src).unwrap(),
            "ship_event = {\n\tid = ns.2\n\tis_triggered_only = yes\n}"
        );
    }

    #[test]
    fn indexes_like_extract() {
        let src = "@cost = 10\n@unused = 1\nbuilding_lab = {\n\tcost = @cost\n}\nbuilding_other = { cost = @unused }\nbuilding_lab = { second = yes }";
        let all = index("common/buildings", src);
        for key in ["building_lab", "building_other"] {
            assert_eq!(all.get(key), extract("common/buildings", key, src).as_ref());
        }
        assert_eq!(all.len(), 2);
        let events = "namespace = ns\ncountry_event = { id = ns.1 }\nship_event = {\n\tid = ns.2\n}";
        assert_eq!(index("events", events).get("ns.2"), extract("events", "ns.2", events).as_ref());
        let loc = "\u{feff}l_english:\n building_lab:0 \"Lab\"\nl_german:\n building_lab:0 \"Labor\"\n";
        let all = index("localisation", loc);
        assert_eq!(all.get("l_german:building_lab"), extract("localisation", "l_german:building_lab", loc).as_ref());
        assert_eq!(all.get("l_english:building_lab").map(String::as_str), Some("building_lab:0 \"Lab\""));
    }

    #[test]
    fn finds_the_object_a_line_is_in() {
        let src = "@var = 3\nfirst = {\n\ta = 1\n}\n\nsecond = {\n\tb = @var\n}\n";
        let (key, text) = object_at("common/x", src, 7).unwrap();
        assert_eq!(key, "second");
        assert_eq!(text, "@var = 3\nsecond = {\n\tb = @var\n}");
        assert_eq!(object_at("common/x", src, 3).unwrap().0, "first");
        assert_eq!(object_at("common/x", src, 5), None);
        assert_eq!(object_at("common/x", src, 1), None);
        assert_eq!(object_at("common/x", src, 0), None);
        let events = "namespace = ns\ncountry_event = { id = ns.1 }\nship_event = {\n\tid = ns.2\n}\n";
        assert_eq!(object_at("events", events, 4).unwrap().0, "ns.2");
        assert_eq!(object_at("events", events, 1), None);
    }

    #[test]
    fn extracts_localisation_lines_under_commented_headers() {
        let src = "l_english: # note\n building_lab:0 \"Lab\"\nl_german: # hinweis\n building_lab:0 \"Labor\"\n";
        assert_eq!(extract("localisation", "l_english:building_lab", src).unwrap(), "building_lab:0 \"Lab\"");
        assert_eq!(extract("localisation", "l_german:building_lab", src).unwrap(), "building_lab:0 \"Labor\"");
    }

    #[test]
    fn extracts_localisation_lines() {
        let src = "\u{feff}l_english:\r\n# Buildings:\r\n building_lab:0 \"Lab\"\r\n building_lab_desc:0 \"A lab\"\nl_german:\n building_lab:0 \"Labor\"\n";
        assert_eq!(extract("localisation", "l_english:building_lab", src).unwrap(), "building_lab:0 \"Lab\"");
        assert_eq!(extract("localisation", "l_german:building_lab", src).unwrap(), "building_lab:0 \"Labor\"");
    }

    #[test]
    fn extracts_inner_keyed_objects() {
        let sets = "component_set = { key = \"SET_1\" icon = \"GFX_1\" }\ncomponent_set = { key = \"SET_2\" icon = \"GFX_2\" }\n";
        assert_eq!(
            extract("common/component_sets", "SET_1", sets).as_deref(),
            Some("component_set = { key = \"SET_1\" icon = \"GFX_1\" }")
        );
        assert_eq!(
            extract("common/component_sets", "SET_2", sets).as_deref(),
            Some("component_set = { key = \"SET_2\" icon = \"GFX_2\" }")
        );
        assert_eq!(object_at("common/component_sets", sets, 2).unwrap().0, "SET_2");

        let tmpls = "@pow = 5\nutility_component_template = { key = \"UTIL_1\" power = @pow }\nweapon_component_template = { key = \"WEAP_1\" }\n";
        assert_eq!(
            extract("common/component_templates", "UTIL_1", tmpls).as_deref(),
            Some("@pow = 5\nutility_component_template = { key = \"UTIL_1\" power = @pow }")
        );
        assert_eq!(
            extract("common/component_templates", "WEAP_1", tmpls).as_deref(),
            Some("weapon_component_template = { key = \"WEAP_1\" }")
        );

        let amb = "ambient_object = { name = \"amb_x\" entity = \"ent_x\" }\n";
        assert_eq!(
            extract("common/ambient_objects", "amb_x", amb).as_deref(),
            Some("ambient_object = { name = \"amb_x\" entity = \"ent_x\" }")
        );

        let msg = "message_type = { key = \"msg_x\" sound = \"s\" }\n";
        assert_eq!(
            extract("common/message_types", "msg_x", msg).as_deref(),
            Some("message_type = { key = \"msg_x\" sound = \"s\" }")
        );

        let ship = "ship_design = { name = \"ship_x\" }\n";
        assert_eq!(
            extract("common/global_ship_designs", "ship_x", ship).as_deref(),
            Some("ship_design = { name = \"ship_x\" }")
        );

        let loc = "defined_text = {\n\tname = pf_planet_type\n\ttext = { localization_key = pf_moon_name }\n}\n";
        assert_eq!(extract("common/scripted_loc", "pf_planet_type", loc).as_deref(), Some(loc.trim_end()));
        assert_eq!(object_at("common/scripted_loc", loc, 2).unwrap().0, "pf_planet_type");

        let proj = "special_project = { key = \"SYNTHETIC_EVOLUTION_PROJECT\" cost = 100 }\n";
        assert_eq!(
            extract("common/special_projects", "SYNTHETIC_EVOLUTION_PROJECT", proj).as_deref(),
            Some("special_project = { key = \"SYNTHETIC_EVOLUTION_PROJECT\" cost = 100 }")
        );

        let rl = "random_list = {\n\tname = \"rl_habitable_normal\"\n\tplanets = { pc_desert }\n}\n";
        assert_eq!(extract("common/planet_classes", "rl_habitable_normal", rl).as_deref(), Some(rl.trim_end()));

        let tf = "terraform_link = {\n\tfrom = pc_barren\n\tto = pc_desert\n}\n";
        assert_eq!(extract("common/terraform", "pc_barren → pc_desert", tf).as_deref(), Some(tf.trim_end()));

        let defines = "@policy = 10\nNGameplay = {\n\tPOLICY_YEARS = @policy\n\tOTHER = 5\n}\nNShips = {\n\tMAX = 3\n}\n";
        assert_eq!(
            extract("common/defines", "NGameplay.POLICY_YEARS", defines).as_deref(),
            Some("@policy = 10\nNGameplay = {\n\tPOLICY_YEARS = @policy\n}")
        );
        assert_eq!(
            extract("common/defines", "NGameplay.OTHER", defines).as_deref(),
            Some("NGameplay = {\n\tOTHER = 5\n}")
        );
        assert_eq!(object_at("common/defines", defines, 3).unwrap().0, "NGameplay.POLICY_YEARS");
        let indexed = index("common/defines", defines);
        assert_eq!(indexed.len(), 3);
        assert!(indexed.contains_key("NGameplay.POLICY_YEARS"));
        assert!(indexed.contains_key("NShips.MAX"));

        let files = Files::default();
        let root = std::env::temp_dir().join(format!("dm-source-tf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("common/terraform")).unwrap();
        std::fs::write(root.join("common/terraform/links.txt"), tf).unwrap();
        assert_eq!(
            files
                .object(&root, "common/terraform/links.txt", "common/terraform", "pc_barren → pc_desert")
                .as_deref(),
            Some(tf.trim_end())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A colon in a name is legal in the game's files, so a relative
    /// path that carries one stays inside the folder it is joined to.
    #[test]
    fn accepts_a_relative_name_with_a_colon_in_it() {
        assert!(is_inside("events/colon_test:1.txt"));
        assert!(is_inside("localisation/x:y"));
        assert!(is_inside("common/buildings/a:b.txt"));
        assert!(is_inside("common\\buildings\\a:b.txt"));
    }

    /// A drive prefix names another drive, so it is refused.
    #[test]
    fn refuses_a_drive_prefix() {
        assert!(!is_inside("C:/x"));
        assert!(!is_inside("C:\\x"));
        assert!(!is_inside("C:x"));
        assert!(!is_inside("C:"));
        assert!(!is_inside("c:/x"));
    }

    /// Absolute paths and paths that climb out stay refused.
    #[test]
    fn refuses_an_absolute_or_climbing_path() {
        assert!(!is_inside("/etc/passwd"));
        assert!(!is_inside("\\\\server\\share"));
        assert!(!is_inside("../x"));
        assert!(!is_inside("common/../../x"));
        assert!(!is_inside("./x"));
        assert!(!is_inside("common//x"));
    }

    /// A file read through a mod's folder must stay inside it: a path
    /// that climbs out, names an absolute file, or follows a symlink
    /// out is refused.
    #[test]
    fn refuses_to_read_a_file_outside_the_mod() {
        let root = std::env::temp_dir().join(format!("dm-source-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (mod_dir, secret) = (root.join("mod"), root.join("secret.txt"));
        std::fs::create_dir_all(mod_dir.join("common")).unwrap();
        std::fs::write(&secret, "SECRET").unwrap();
        std::fs::write(mod_dir.join("common/a.txt"), "inside").unwrap();

        let files = Files::default();
        assert_eq!(files.text(&mod_dir, "common/a.txt").as_deref().map(String::as_str), Some("inside"));
        assert_eq!(files.text(&mod_dir, "../secret.txt"), None);
        assert_eq!(files.text(&mod_dir, &secret.to_string_lossy()), None);
        assert_eq!(files.text(&mod_dir, "common/../../secret.txt"), None);

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret, mod_dir.join("link.txt")).unwrap();
            assert_eq!(files.text(&mod_dir, "link.txt"), None, "a symlink out of the mod is refused");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Checks every key of the game's own defines files parses back as a
    /// one-key block. `DRUKHAL_GAME` is the game folder.
    #[test]
    #[ignore]
    fn defines_index_the_game() {
        let Some(game) = std::env::var_os("DRUKHAL_GAME").map(PathBuf::from) else {
            println!("SURVEY skipped: set DRUKHAL_GAME");
            return;
        };
        let dir = game.join("common/defines");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "txt"))
            .collect();
        files.sort();
        let mut keys = 0;
        for file in files {
            let src = std::fs::read_to_string(&file).unwrap();
            let index = define_index(&src).unwrap();
            keys += index.len();
            for (key, text) in index {
                assert!(script::parse(&text).is_ok(), "{}: {key}:\n{text}", file.display());
            }
        }
        println!("SURVEY defines files={} keys={keys}", std::fs::read_dir(&dir).unwrap().count());
    }

    #[test]
    fn extracts_transitive_and_cyclic_vars_and_detects_collisions() {
        let src = "@a = 10\n@b = @a\n@unused = 99\nbuilding_x = {\n\tcost = @b\n}\n";
        let extracted = extract("common/buildings", "building_x", src).unwrap();
        assert!(extracted.contains("@a = 10"), "{extracted}");
        assert!(extracted.contains("@b = @a"), "{extracted}");
        assert!(!extracted.contains("@unused"), "{extracted}");

        let cyclic = "@x = @y\n@y = @x\nbuilding_c = {\n\tcost = @x\n}\n";
        let extracted_c = extract("common/buildings", "building_c", cyclic).unwrap();
        assert!(extracted_c.contains("@x = @y") && extracted_c.contains("@y = @x"));

        let right = "@a = 20\n@b = @a\nbuilding_x = {\n\tcost = @b\n}\n";
        let collisions = var_collisions(src, "building_x = { cost = @b }", right, "building_x = { cost = @b }");
        assert_eq!(
            collisions,
            vec![VarCollision {
                name: "@a".into(),
                left_value: "10".into(),
                right_value: "20".into(),
            }]
        );
    }
}
