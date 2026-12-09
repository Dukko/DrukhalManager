//! Merging several mods' copies of the same file.
//!
//! The game loads only the last copy of a file path, so everything the other
//! copies add or change is lost. Instead of merging whole files (which can
//! be very large), each copy is split into its top-level objects and those
//! are combined one by one:
//!
//! - an object every copy agrees on is kept;
//! - an object only some copies have is kept, which recovers what the
//!   overridden copies would have lost;
//! - when only one distinct change from the base game exists, it wins;
//! - anything else is a real conflict, resolved per object (by AI or by the
//!   last copy's version).
//!
//! Objects are named by their key, or for a type keyword repeated within a
//! file (`ambient_object = { name = x }`) by that keyword plus the object's
//! `name`, `key` or `id`. In `.gui` and `.gfx` files the objects sit inside
//! top-level blocks (`guiTypes = { ... }`, `spriteTypes = { ... }`), which
//! are rebuilt around them.

use std::collections::{BTreeMap, HashSet};

use super::ai::MergedScript;
use super::patch::Print;
use super::source::Source;
use super::validate::{Severity, script_file_problems};
use crate::paradox::script::{self, Entries, Entry};

/// Whether `path` is a file this module can split into objects.
pub fn can_split(path: &str) -> bool {
    if super::conflicts::FRAGMENT_FOLDERS.iter().any(|f| super::conflicts::is_under(path, f)) {
        return false;
    }
    mergeable(path)
}

/// Whether `path` is a file that can be merged (either split into objects or merged as a whole file).
pub fn mergeable(path: &str) -> bool {
    let Some((dir, file)) = path.rsplit_once('/') else { return false };
    if super::conflicts::PATHS_CASE_SENSITIVE {
        (file.ends_with(".txt") && (dir.starts_with("common/") || dir == "events"))
            || ((path.starts_with("localisation/") || path.starts_with("localization/")) && file.ends_with(".yml"))
            || file.ends_with(".asset")
            || wrapped(path)
    } else {
        let lower = path.to_lowercase();
        let Some((dir, _)) = lower.rsplit_once('/') else { return false };
        (lower.ends_with(".txt") && (dir.starts_with("common/") || dir == "events"))
            || ((lower.starts_with("localisation/") || lower.starts_with("localization/")) && lower.ends_with(".yml"))
            || lower.ends_with(".asset")
            || wrapped(&lower)
    }
}

/// `.gui` and `.gfx` files, whose objects sit inside top-level blocks.
fn wrapped(path: &str) -> bool {
    if super::conflicts::PATHS_CASE_SENSITIVE {
        path.ends_with(".gui") || path.ends_with(".gfx")
    } else {
        let lower = path.to_lowercase();
        lower.ends_with(".gui") || lower.ends_with(".gfx")
    }
}

/// The object category of a mergeable file's path, as used for object
/// conflicts (and for prompting).
pub fn category(path: &str) -> String {
    if super::conflicts::is_under(path, "localisation") || super::conflicts::is_under(path, "localization") {
        return "localisation".into();
    }
    path.rsplit_once('/').map_or(String::new(), |(dir, _)| dir.to_owned())
}

/// Whether `category` is a scripted-variables folder, where each top-level
/// `@variable` is an object rather than file preamble.
fn is_scripted_variables(category: &str) -> bool {
    super::conflicts::vfs_paths_equal(category, "common/scripted_variables") || super::conflicts::is_under(category, "common/scripted_variables")
}

/// One mod's copy of the file.
#[derive(Debug, Clone)]
pub struct Version {
    pub label: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Every copy that has it agrees.
    Same,
    /// Missing from the copy that wins today; kept from these copies.
    Recovered(Vec<String>),
    /// Copies disagree, but only one of them differs from the base game.
    OneChange(String),
    /// Copies make different changes. `sources` holds each distinct version.
    Conflict { sources: Vec<Source>, vanilla: Option<Source> },
}

#[derive(Debug, Clone)]
pub struct Item {
    /// For `.gui`/`.gfx` files, the top-level block it sits in, e.g.
    /// `spriteTypes`.
    pub group: Option<String>,
    pub key: String,
    /// The text that goes in the merged file. For conflicts this starts as
    /// the winning copy's version until it's merged.
    pub text: String,
    pub status: Status,
    /// Set once a conflict has been merged.
    pub resolved: bool,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub category: String,
    /// Type keywords repeated within the file, as `(group, keyword)` in
    /// lower case: objects using them are named by their `name`/`key`/`id`.
    repeated: Repeated,
    /// Leading lines that aren't objects: `namespace`, `@variables`, or the
    /// localisation language header.
    pub preamble: Vec<String>,
    pub items: Vec<Item>,
}

impl Plan {
    pub fn conflicts(&self) -> impl Iterator<Item = (usize, &Item)> {
        self.items.iter().enumerate().filter(|(_, i)| matches!(i.status, Status::Conflict { .. }))
    }

    pub fn render(&self) -> String {
        if self.category == "localisation" {
            // Each language's entries under its own header, in the order
            // the headers came; entries before any header stay on top.
            let languages: Vec<&str> = self.preamble.iter().map(|h| h.trim_end_matches(':')).collect();
            let language = |item: &Item| item.key.split_once(':').map_or("", |(l, _)| l).to_owned();
            let mut out = String::from("\u{feff}");
            let mut lines: Vec<String> = self
                .items
                .iter()
                .filter(|i| !languages.contains(&language(i).as_str()))
                .map(|i| format!(" {}", i.text))
                .collect();
            for (header, name) in self.preamble.iter().zip(&languages) {
                lines.push(header.clone());
                lines.extend(self.items.iter().filter(|i| language(i) == *name).map(|i| format!(" {}", i.text)));
            }
            out.push_str(&lines.join("\n"));
            out.push('\n');
            return out;
        }
        let mut out = String::from("# Merged by DrukhalManager.\n");
        for line in &self.preamble {
            out.push_str(line);
            out.push('\n');
        }
        // Wrappers in order of first use, spelled as first seen.
        let mut groups: Vec<&Option<String>> = Vec::new();
        for item in &self.items {
            if !groups.iter().any(|g| **g == item.group) {
                groups.push(&item.group);
            }
        }
        for group in groups {
            let items = self.items.iter().filter(|i| &i.group == group);
            match group {
                None => {
                    for item in items {
                        out.push('\n');
                        out.push_str(&item.text);
                        out.push('\n');
                    }
                }
                Some(name) => {
                    // Objects keep their own lines' indentation; only the
                    // first line was cut from mid-line.
                    out.push_str(&format!("\n{name} = {{\n"));
                    for (i, item) in items.enumerate() {
                        if i > 0 {
                            out.push('\n');
                        }
                        out.push('\t');
                        out.push_str(&item.text);
                        out.push('\n');
                    }
                    out.push_str("}\n");
                }
            }
        }
        out
    }

    /// Checks an AI's merge of item `index`: it must define that object and
    /// nothing else. Returns the text to use.
    pub fn validate_item(&self, index: usize, text: &str) -> Result<String, String> {
        let item = &self.items[index];
        if self.category == "localisation" {
            let (vanilla, sources) = match &item.status {
                Status::Conflict { sources, vanilla } => (vanilla.as_ref(), sources.as_slice()),
                _ => (None, &[][..]),
            };
            let validation = super::validate::validate_object_gated("localisation", &item.key, text, vanilla, &[], sources, None, None);
            return match validation.error_summary() {
                Some(err) => Err(err),
                None => Ok(validation.normalized),
            };
        }
        let entries = script::parse(text).map_err(|e| tf!("The merged script has a syntax error at {error}", error = e))?;
        let mut defined = Vec::new();
        for entry in &entries {
            match entry {
                // A scripted-variable merge's object is the `@variable`
                // itself; other `@variable` lines stay preamble.
                Entry::Assign { key, .. } if key.starts_with('@') => {
                    if key.as_str() == item.key {
                        defined.push(key.clone());
                    }
                }
                _ => defined.push(object_key(&self.category, &item.group, entry, &self.repeated)?),
            }
        }
        match &defined[..] {
            [key] if *key == item.key => {}
            _ => return Err(tf!("The merged script must define `{key}` and nothing else", key = &item.key)),
        }
        match script_file_problems(&self.category, text).into_iter().find(|p| p.severity == Severity::Error) {
            Some(problem) => Err(problem.message),
            None => Ok(text.trim().to_owned()),
        }
    }
}

type Repeated = HashSet<(Option<String>, String)>;

/// One object in a file: where it sits, its name, its original text, and
/// its parsed form (for comparing versions regardless of formatting).
#[derive(Debug, Clone)]
struct Object {
    group: Option<String>,
    key: String,
    text: String,
    entry: Option<Entry>,
}

impl Object {
    fn is(&self, group: &Option<String>, key: &str) -> bool {
        self.group == *group && self.key == key
    }
}

/// A file's objects in order, plus its preamble lines by key.
struct Split {
    preamble: Vec<(String, String)>,
    objects: Vec<Object>,
}

/// A parsed copy's lists of objects (the top level, or each wrapper's
/// contents), each entry with its original text.
type Lists = Vec<(Option<String>, Vec<(Entry, String)>)>;

fn parse_lists(wrapped: bool, scripted_variables: bool, src: &str) -> Result<(Vec<(String, String)>, Lists), String> {
    let entries = script::parse_with_spans(src).map_err(|e| format!("could not be read ({e})"))?;
    let mut preamble = Vec::new();
    let mut top = Vec::new();
    let mut lists: Lists = Vec::new();
    for (entry, range) in entries {
        let text = src[range.clone()].to_owned();
        match &entry {
            Entry::Assign { key, .. } if key.eq_ignore_ascii_case("namespace") || (key.starts_with('@') && !scripted_variables) => {
                preamble.push((key.clone(), text))
            }
            Entry::Assign { key, value, .. } if wrapped => {
                let (Some(_), Some(open)) = (value.as_block(), text.find('{')) else {
                    return Err(format!("has `{key}` at the top level outside a block, which can't be merged object by object"));
                };
                // The block's contents, between its braces.
                let inner = &text[open + 1..text.len() - 1];
                let children = script::parse_with_spans(inner).map_err(|e| format!("could not be read ({e})"))?;
                let mut list = Vec::new();
                for (child, range) in children {
                    if let Entry::Item(_) = child {
                        return Err(format!("has bare values in `{key}`, which can't be merged object by object"));
                    }
                    list.push((child, inner[range].to_owned()));
                }
                // A file may repeat a wrapper; its contents join the first.
                match lists.iter_mut().find(|(g, _)| g.as_ref() == Some(key)) {
                    Some((_, existing)) => existing.extend(list),
                    None => lists.push((Some(key.clone()), list)),
                }
            }
            Entry::Assign { .. } => top.push((entry, text)),
            Entry::Item(_) => return Err("has bare values at the top level, which can't be merged object by object".into()),
        }
    }
    if !wrapped {
        lists.push((None, top));
    }
    Ok((preamble, lists))
}

/// Type keywords used more than once in one of `lists`.
fn repeated_in(lists: &Lists, out: &mut Repeated) {
    for (group, entries) in lists {
        let mut seen = HashSet::new();
        for (entry, _) in entries {
            if let Entry::Assign { key, .. } = entry
                && !seen.insert(key.clone())
            {
                out.insert((group.clone(), key.clone()));
            }
        }
    }
}

/// The name an object is merged under. See the module docs.
fn object_key(category: &str, group: &Option<String>, entry: &Entry, repeated: &Repeated) -> Result<String, String> {
    let Entry::Assign { key, value, .. } = entry else {
        return Err("has a bare value where an object should be".into());
    };
    if category == "events" && group.is_none() {
        return Ok(value.as_block().and_then(|b| b.scalar("id")).map_or(key.clone(), str::to_owned));
    }
    if !repeated.contains(&(group.clone(), key.clone())) {
        return Ok(key.clone());
    }
    let block = value.as_block();
    // Terraforming links are named by the planet classes they join.
    let link = block.and_then(|b| Some(format!("{} → {}", b.scalar("from")?, b.scalar("to")?)));
    let name = block
        .and_then(|b| ["name", "key", "id"].iter().find_map(|f| b.scalar(f)))
        .map(str::to_owned)
        .or(link);
    // Font overrides reuse a font's name, once per set of languages.
    let languages = block.map(|b| b.scalar_items("languages")).unwrap_or_default();
    match name {
        Some(name) if !languages.is_empty() => Ok(format!("{key} {name} ({})", languages.join(" "))),
        Some(name) => Ok(format!("{key} {name}")),
        None => Err(format!("defines `{key}` more than once without a name, so it can't be merged object by object")),
    }
}

fn split(category: &str, wrapped: bool, src: &str, repeated: &Repeated) -> Result<Split, String> {
    if category == "localisation" {
        let mut preamble = Vec::new();
        let mut objects = Vec::new();
        let mut language = String::new();
        for line in src.lines() {
            let line = line.trim_start_matches('\u{feff}');
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if !line.starts_with([' ', '\t']) && trimmed.ends_with(':') {
                // A file may hold several languages, each under its header;
                // a repeated header continues that language.
                language = trimmed.trim_end_matches(':').to_owned();
                if !preamble.iter().any(|(l, _)| *l == language) {
                    preamble.push((language.clone(), trimmed.to_owned()));
                }
                continue;
            }
            let Some((key, _)) = trimmed.split_once(':') else { continue };
            objects.push(Object {
                group: None,
                key: format!("{language}:{key}"),
                text: trimmed.to_owned(),
                entry: None,
            });
        }
        return check_unique(Split { preamble, objects });
    }

    let (preamble, lists) = parse_lists(wrapped, is_scripted_variables(category), src)?;
    let mut objects = Vec::new();
    for (group, entries) in lists {
        for (entry, text) in entries {
            let key = object_key(category, &group, &entry, repeated)?;
            objects.push(Object {
                group: group.clone(),
                key,
                text,
                entry: Some(entry),
            });
        }
    }
    check_unique(Split { preamble, objects })
}

fn check_unique(split: Split) -> Result<Split, String> {
    let mut seen = HashSet::new();
    for o in &split.objects {
        if !seen.insert((&o.group, o.key.as_str())) {
            return Err(format!("defines `{}` more than once, so it can't be merged object by object yet", o.key));
        }
    }
    Ok(split)
}

/// Compares two versions of an object: parsed when possible, so formatting
/// and comments don't count as changes. Keys and values compare case-sensitively.
fn same(a: &Object, b: &Object) -> bool {
    match (&a.entry, &b.entry) {
        (Some(x), Some(y)) => x == y,
        _ => a.text.split_whitespace().eq(b.text.split_whitespace()),
    }
}

/// Plans the merge of `versions` (in load order; the last one wins today).
pub fn plan(path: &str, vanilla: Option<&str>, versions: &[Version]) -> Result<Plan, String> {
    let category = category(path);
    let wrapped = wrapped(path);
    let scripted_variables = is_scripted_variables(&category);

    // Which type keywords repeat, across every copy, so that every copy
    // names an object the same way.
    let mut repeated = Repeated::new();
    if category != "localisation" {
        for v in versions {
            let (_, lists) = parse_lists(wrapped, scripted_variables, &v.text).map_err(|e| format!("{}'s copy {e}", v.label))?;
            repeated_in(&lists, &mut repeated);
        }
        if let Some(Ok((_, lists))) = vanilla.map(|src| parse_lists(wrapped, scripted_variables, src)) {
            repeated_in(&lists, &mut repeated);
        }
    }

    let splits: Vec<Split> = versions
        .iter()
        .map(|v| split(&category, wrapped, &v.text, &repeated).map_err(|e| format!("{}'s copy {e}", v.label)))
        .collect::<Result<_, _>>()?;
    let vanilla = vanilla.and_then(|src| split(&category, wrapped, src, &repeated).ok());
    let find = |s: &Split, group: &Option<String>, key: &str| s.objects.iter().find(|o| o.is(group, key)).cloned();

    // Objects in the winning copy's order, then any the others add.
    let mut keys: Vec<(Option<String>, String)> = Vec::new();
    for s in splits.iter().rev() {
        for o in &s.objects {
            if !keys.iter().any(|(g, k)| o.is(g, k)) {
                keys.push((o.group.clone(), o.key.clone()));
            }
        }
    }

    let winner = splits.len() - 1;
    let mut items = Vec::new();
    for (group, key) in keys {
        let present: Vec<(usize, Object)> = splits.iter().enumerate().filter_map(|(i, s)| find(s, &group, &key).map(|o| (i, o))).collect();
        let base = vanilla.as_ref().and_then(|v| find(v, &group, &key));
        let (last_index, last) = present.last().unwrap().clone();

        // Distinct versions, highest priority first.
        let mut distinct: Vec<(usize, Object)> = Vec::new();
        for (i, o) in present.iter().rev() {
            if !distinct.iter().any(|(_, d)| same(d, o)) {
                distinct.push((*i, o.clone()));
            }
        }

        let (text, status) = if distinct.len() == 1 {
            let status = if last_index == winner {
                Status::Same
            } else {
                Status::Recovered(present.iter().map(|(i, _)| versions[*i].label.clone()).collect())
            };
            (last.text.clone(), status)
        } else {
            let changed: Vec<&(usize, Object)> = distinct.iter().filter(|(_, o)| base.as_ref().is_none_or(|b| !same(b, o))).collect();
            match (&base, changed.as_slice()) {
                (Some(_), [only]) => (only.1.text.clone(), Status::OneChange(versions[only.0].label.clone())),
                _ => {
                    let sources = distinct
                        .iter()
                        .rev()
                        .map(|(i, o)| Source {
                            label: versions[*i].label.clone(),
                            file: path.to_owned(),
                            text: o.text.clone(),
                        })
                        .collect();
                    let vanilla = base.as_ref().map(|b| Source {
                        label: "Vanilla".into(),
                        file: path.to_owned(),
                        text: b.text.clone(),
                    });
                    (last.text.clone(), Status::Conflict { sources, vanilla })
                }
            }
        };
        items.push(Item {
            group,
            key,
            text,
            status,
            resolved: false,
        });
    }

    // Preamble: union by key, the winning copy's line first.
    let mut preamble: Vec<(String, String)> = Vec::new();
    for s in splits.iter().rev() {
        for (key, line) in &s.preamble {
            if !preamble.iter().any(|(k, _)| k == key) {
                preamble.push((key.clone(), line.clone()));
            }
        }
    }
    preamble.sort_by_key(|(k, _)| !k.eq_ignore_ascii_case("namespace"));
    Ok(Plan {
        category,
        repeated,
        preamble: preamble.into_iter().map(|(_, l)| l).collect(),
        items,
    })
}

/// Checks a merged script file parses before it's saved.
pub fn validate(category: &str, text: &str) -> Result<(), String> {
    if category == "localisation" {
        if let Some(problem) = super::validate::localisation_problems(text).into_iter().next() {
            return Err(problem);
        }
        return Ok(());
    }
    script::parse(text).map_err(|e| tf!("This file has a syntax error at {error}", error = e))?;
    match script_file_problems(category, text).into_iter().find(|p| p.severity == Severity::Error) {
        Some(problem) => Err(problem.message),
        None => Ok(()),
    }
}

/// Inline scripts produced by AI merges inside the file-merge dialog, held in
/// memory until the user actually commits a Save.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StagedScripts {
    by_item: BTreeMap<usize, Vec<MergedScript>>,
    changed: bool,
}

/// Ordered write plan produced when saving a file merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavePlan {
    /// Merged inline scripts to write before the merged file itself.
    pub scripts: Vec<MergedScript>,
    /// Script names to record on the file's manifest entry after saving, or
    /// `None` if AI inline scripts were never applied in this session.
    pub record_scripts: Option<Vec<String>>,
}

impl StagedScripts {
    /// Records the inline scripts produced by an AI merge of item `index`,
    /// replacing any earlier scripts staged for that item.
    pub fn stage(&mut self, item_index: usize, scripts: Vec<MergedScript>) {
        self.changed = true;
        self.by_item.insert(item_index, scripts);
    }

    /// Drops staged scripts for `item_index` (for example when the user picks
    /// a mod copy manually instead of keeping the AI merge).
    pub fn unstage(&mut self, item_index: usize) {
        self.by_item.remove(&item_index);
    }

    /// Deduplicated staged scripts in item order (by VFS path matching,
    /// keeping the latest version if two items touch the same script).
    pub fn scripts(&self) -> Vec<MergedScript> {
        let mut out: Vec<MergedScript> = Vec::new();
        for script in self.by_item.values().flatten() {
            if let Some(existing) = out.iter_mut().find(|s| super::conflicts::vfs_paths_equal(&s.name, &script.name)) {
                *existing = script.clone();
            } else {
                out.push(script.clone());
            }
        }
        out
    }

    /// Validates `text` for `category` and builds the ordered save plan
    /// without performing any writes.
    pub fn prepare_save(&self, category: &str, text: &str) -> Result<SavePlan, String> {
        validate(category, text)?;
        let scripts = self.scripts();
        let record_scripts = self.changed.then(|| scripts.iter().map(|s| s.name.clone()).collect());
        Ok(SavePlan { scripts, record_scripts })
    }
}

/// Validates `text` and commits a file merge in order:
/// 1. Validate `text` before writing anything.
/// 2. Write every staged inline script (`save_script`).
/// 3. Write the merged file (`save_file`).
/// 4. Record the file's inline script references (`set_file_scripts`), if any
///    AI item merge ran.
pub fn commit_save(
    path: &str,
    text: &str,
    staged: &StagedScripts,
    mut save_script: impl FnMut(&str, &str, Vec<Print>) -> Result<(), String>,
    save_file: impl FnOnce(&str) -> Result<(), String>,
    set_file_scripts: impl FnOnce(&str, Vec<String>) -> Result<(), String>,
) -> Result<(), String> {
    let category = category(path);
    let plan = staged.prepare_save(&category, text)?;
    for script in &plan.scripts {
        save_script(&script.name, &script.script, script.prints.clone())?;
    }
    save_file(text)?;
    if let Some(names) = plan.record_scripts {
        set_file_scripts(path, names)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn v(label: &str, text: &str) -> Version {
        Version {
            label: label.into(),
            text: text.into(),
        }
    }

    #[test]
    fn combines_objects_three_ways() {
        let vanilla = "lab = { cost = 10 }\nfarm = { cost = 5 }\nmine = { cost = 7 }";
        let a = "@x = 1\nlab = { cost = 20 }\nfarm = { cost = 5 }\nmine = { cost = 8 }\nonly_a = { }";
        let b = "lab = {\n\tcost = 10 # same as vanilla, different formatting\n}\nfarm = { cost = 6 }\nmine = { cost = 9 }";
        let plan = plan("common/buildings/00_buildings.txt", Some(vanilla), &[v("A", a), v("B", b)]).unwrap();

        let by_key: HashMap<&str, &Item> = plan.items.iter().map(|i| (i.key.as_str(), i)).collect();
        assert_eq!(
            plan.items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(),
            ["lab", "farm", "mine", "only_a"],
            "winner's order, extras after"
        );
        assert_eq!(by_key["lab"].status, Status::OneChange("A".into()), "B only reformatted vanilla");
        assert_eq!(by_key["lab"].text, "lab = { cost = 20 }");
        assert_eq!(by_key["farm"].status, Status::OneChange("B".into()));
        assert!(matches!(&by_key["mine"].status, Status::Conflict { sources, vanilla: Some(_) } if sources.len() == 2 && sources[0].label == "A"));
        assert_eq!(by_key["mine"].text, "mine = { cost = 9 }", "starts as the winner's version");
        assert_eq!(by_key["only_a"].status, Status::Recovered(vec!["A".into()]));
        assert_eq!(plan.preamble, ["@x = 1"]);
        assert_eq!(plan.conflicts().count(), 1);

        let rendered = plan.render();
        assert!(rendered.starts_with("# Merged by DrukhalManager.\n@x = 1\n\nlab = { cost = 20 }"));
        validate(&plan.category, &rendered).unwrap();
    }

    #[test]
    fn without_vanilla_differences_conflict() {
        let plan = plan(
            "events/x.txt",
            None,
            &[
                v("A", "namespace = x\ncountry_event = { id = x.1 a = yes }"),
                v("B", "namespace = x\ncountry_event = { id = x.1 b = yes }\ncountry_event = { id = x.2 }"),
            ],
        )
        .unwrap();
        assert_eq!(plan.items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(), ["x.1", "x.2"]);
        assert!(matches!(plan.items[0].status, Status::Conflict { vanilla: None, .. }));
        assert_eq!(plan.items[1].status, Status::Same);
        assert!(plan.render().contains("namespace = x\n\ncountry_event = { id = x.1 b = yes }"));
    }

    #[test]
    fn merges_localisation_by_key() {
        let a = "\u{feff}l_english:\n # comment\n lab:0 \"Lab\"\n farm:0 \"Farm\"\n";
        let b = "l_english:\n lab:0 \"Laboratory\"\n";
        let plan = plan("localisation/english/x_l_english.yml", None, &[v("A", a), v("B", b)]).unwrap();
        assert!(matches!(plan.items[0].status, Status::Conflict { .. }));
        assert_eq!(plan.items[1].status, Status::Recovered(vec!["A".into()]));
        assert_eq!(plan.render(), "\u{feff}l_english:\n lab:0 \"Laboratory\"\n farm:0 \"Farm\"\n");
    }

    #[test]
    fn merges_localisation_with_several_languages() {
        let a = "\u{feff}l_english:\n lab:0 \"Lab\"\n farm:0 \"Farm\"\nl_german:\n lab:0 \"Labor\"\n farm:0 \"Farm\"\n";
        let b = "l_german:\n lab:0 \"Forschungslabor\"\nl_english:\n lab:0 \"Laboratory\"\nl_french:\n lab:0 \"Laboratoire\"\nl_german:\n mine:0 \"Mine\"\n";
        let plan = plan("localisation/x_l_english.yml", None, &[v("A", a), v("B", b)]).unwrap();
        let status = |key: &str| &plan.items.iter().find(|i| i.key == key).unwrap().status;
        assert!(matches!(status("l_english:lab"), Status::Conflict { .. }));
        assert!(
            matches!(status("l_german:lab"), Status::Conflict { .. }),
            "same key, other language: its own conflict"
        );
        assert_eq!(*status("l_german:farm"), Status::Recovered(vec!["A".into()]));
        assert_eq!(*status("l_german:mine"), Status::Same, "a repeated header continues its language");
        assert_eq!(*status("l_french:lab"), Status::Same);
        assert_eq!(
            plan.render(),
            "\u{feff}l_german:\n lab:0 \"Forschungslabor\"\n mine:0 \"Mine\"\n farm:0 \"Farm\"\nl_english:\n lab:0 \"Laboratory\"\n farm:0 \"Farm\"\nl_french:\n lab:0 \"Laboratoire\"\n",
            "the winner's languages in its order, each entry under its own header"
        );
        let german = plan.items.iter().position(|i| i.key == "l_german:lab").unwrap();
        assert_eq!(plan.validate_item(german, "lab:0 \"Labor (neu)\"").unwrap(), "lab:0 \"Labor (neu)\"");

        // Entries before any header stay above the headers.
        let plan = plan_of(
            "localisation/x_l_english.yml",
            &[" stray:0 \"S\"\nl_english:\n a:0 \"A\"\n", "l_english:\n a:0 \"A\"\n"],
        );
        assert_eq!(plan.render(), "\u{feff} stray:0 \"S\"\nl_english:\n a:0 \"A\"\n");
    }

    #[test]
    fn file_saves_get_the_shared_checks_but_not_coverage() {
        let err = validate("common/buildings/00.txt", "b = { cost = { a = 1 } cost = { a = 2 } }").unwrap_err();
        assert!(err.contains("`cost`"), "{err}");
        assert!(validate("common/buildings/00.txt", "b = {").is_err());
        assert!(
            validate("common/buildings/00.txt", "b = { cost = { a = 1 } }").is_ok(),
            "dropping a mod's addition is the user's call"
        );

        let a = "b = { cost = { a = 1 } }";
        let plan = plan_of("common/buildings/00.txt", &[a, "b = { cost = { a = 2 } extra = yes }"]);
        assert!(
            plan.validate_item(0, "b = { cost = { a = 1 } cost = { a = 2 } }").is_err(),
            "duplicate single-valued key"
        );
        assert!(plan.validate_item(0, "b = { cost = { a = 3 } }").is_ok(), "dropping the other mod's extra");
    }

    #[test]
    fn valid_inline_script_with_placeholders_passes() {
        let text = "@v = 3\nif = {\n\tlimit = { has_resource = { type = $RES$ amount >= $AMOUNT$ } }\n\tadd_resource = { $RES$ = @v }\n}";
        assert!(validate("common/inline_scripts", text).is_ok());
    }

    #[test]
    fn merges_repeated_type_keywords_by_name() {
        let a = "ambient_object = { name = x scale = 1 }\nambient_object = { name = y scale = 1 }";
        let b = "ambient_object = { name = x scale = 2 }\nambient_object = { name = z }";
        let plan = plan(
            "common/ambient_objects/x.txt",
            Some("ambient_object = { name = x scale = 1 }"),
            &[v("A", a), v("B", b)],
        )
        .unwrap();
        assert_eq!(
            plan.items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(),
            ["ambient_object x", "ambient_object z", "ambient_object y"]
        );
        assert_eq!(plan.items[0].status, Status::OneChange("B".into()));
        assert_eq!(plan.items[2].status, Status::Recovered(vec!["A".into()]));
        validate(&plan.category, &plan.render()).unwrap();

        // A copy with just one still names it the same way.
        let plan = plan_of("common/ambient_objects/x.txt", &[a, "ambient_object = { name = x scale = 3 }"]);
        assert_eq!(plan.items[0].key, "ambient_object x");
        assert!(matches!(plan.items[0].status, Status::Conflict { .. }));
        assert_eq!(
            plan.validate_item(0, "ambient_object = { name = x scale = 4 }").unwrap(),
            "ambient_object = { name = x scale = 4 }"
        );
        assert!(plan.validate_item(0, "ambient_object = { name = q }").is_err(), "a different object");
        assert!(
            plan.validate_item(0, "ambient_object = { name = x }\nambient_object = { name = y }").is_err(),
            "more than asked"
        );

        let fonts = plan_of(
            "interface/fonts.gfx",
            &[
                "bitmapfonts = {\n\tbitmapfont_override = { name = f languages = { l_russian } }\n\tbitmapfont_override = { name = f languages = { l_japanese } }\n}",
                "",
            ],
        );
        assert_eq!(
            fonts.items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(),
            ["bitmapfont_override f (l_russian)", "bitmapfont_override f (l_japanese)"]
        );

        let links = plan_of(
            "common/terraform/x.txt",
            &["terraform_link = { from = a to = b }\nterraform_link = { from = a to = c }", ""],
        );
        assert_eq!(links.items[1].key, "terraform_link a → c");

        let err = plan_err("common/x/x.txt", &["thing = { a = 1 }\nthing = { b = 2 }", ""]);
        assert!(err.contains("without a name"), "{err}");
    }

    #[test]
    fn merges_gui_and_gfx_inside_their_blocks() {
        let a = "spriteTypes = {\n\tspriteType = {\n\t\tname = \"GFX_a\"\n\t\ttexturefile = \"a.dds\"\n\t}\n\tspriteType = { name = \"GFX_b\" texturefile = \"b.dds\" }\n}\n";
        let b = "# B's sprites\nspriteTypes = {\n\tspriteType = { name = \"GFX_a\" texturefile = \"a_new.dds\" }\n}\nobjectTypes = {\n\tpdxmesh = { name = \"m\" }\n}\n";
        let plan = plan("interface/x.gfx", None, &[v("A", a), v("B", b)]).unwrap();
        assert_eq!(
            plan.items.iter().map(|i| (i.group.as_deref().unwrap(), i.key.as_str())).collect::<Vec<_>>(),
            [
                ("spriteTypes", "spriteType GFX_a"),
                ("objectTypes", "pdxmesh"),
                ("spriteTypes", "spriteType GFX_b")
            ]
        );
        assert!(matches!(plan.items[0].status, Status::Conflict { .. }));
        assert_eq!(plan.items[2].status, Status::Recovered(vec!["A".into()]));
        let rendered = plan.render();
        assert_eq!(
            rendered,
            "# Merged by DrukhalManager.\n\nspriteTypes = {\n\tspriteType = { name = \"GFX_a\" texturefile = \"a_new.dds\" }\n\n\tspriteType = { name = \"GFX_b\" texturefile = \"b.dds\" }\n}\n\nobjectTypes = {\n\tpdxmesh = { name = \"m\" }\n}\n"
        );
        validate(&plan.category, &rendered).unwrap();

        // Multi-line objects keep their indentation.
        let plan = plan_of(
            "interface/x.gui",
            &["guiTypes = {\n\tcontainerWindowType = {\n\t\tname = \"w\"\n\t}\n}", "guiTypes = { }"],
        );
        assert_eq!(
            plan.render(),
            "# Merged by DrukhalManager.\n\nguiTypes = {\n\tcontainerWindowType = {\n\t\tname = \"w\"\n\t}\n}\n"
        );

        assert!(plan_err("interface/x.gui", &["guiTypes = { 1 2 }", ""]).contains("bare values"));
        assert!(
            can_split("interface/x.gui")
                && can_split("gfx/x.gfx")
                && can_split("common/governments/civics/x.txt")
                && can_split("localisation/english/x_l_english.yml")
                && can_split("events/x.txt")
        );
        assert!(!can_split("gfx/x.dds") && !can_split("common/x.csv") && !can_split("common/inline_scripts/a/b.txt"));
        assert!(mergeable("common/inline_scripts/a/b.txt") && !mergeable("gfx/x.dds") && !mergeable("common/x.csv"));
    }

    #[test]
    fn scripted_variables_are_objects_not_preamble() {
        let vanilla = "@my_cost = 100\n@shared = 1";
        let a = "@my_cost = 100\n@shared = 1\n@only_a = 2";
        let b = "@my_cost = 200\n@shared = 1\n@only_b = 3";
        let plan = plan("common/scripted_variables/00_vars.txt", Some(vanilla), &[v("A", a), v("B", b)]).unwrap();
        assert!(
            plan.items
                .iter()
                .any(|i| i.key == "@my_cost" && matches!(&i.status, Status::OneChange(name) if name == "B"))
        );
        assert!(plan.items.iter().any(|i| i.key == "@only_a" && matches!(i.status, Status::Recovered(_))));
        let idx = plan.items.iter().position(|i| i.key == "@only_a").unwrap();
        assert_eq!(plan.validate_item(idx, "@only_a = 2").unwrap(), "@only_a = 2");
        assert!(plan.validate_item(idx, "@only_b = 2").is_err());
        validate(&plan.category, &plan.render()).unwrap();
    }

    fn plan_of(path: &str, texts: &[&str]) -> Plan {
        let versions: Vec<Version> = texts.iter().enumerate().map(|(i, t)| v(&format!("M{i}"), t)).collect();
        plan(path, None, &versions).unwrap()
    }

    fn plan_err(path: &str, texts: &[&str]) -> String {
        let versions: Vec<Version> = texts.iter().enumerate().map(|(i, t)| v(&format!("M{i}"), t)).collect();
        plan(path, None, &versions).unwrap_err()
    }

    fn staged_script(name: &str, text: &str) -> MergedScript {
        MergedScript {
            name: name.to_owned(),
            script: text.to_owned(),
            prints: Vec::new(),
        }
    }

    #[test]
    fn staged_scripts_write_nothing_on_cancel() {
        let user = std::env::temp_dir().join(format!("drukhal-file-merge-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&user);
        let patch = crate::merge::patch::Patch::open(&user, &crate::merge::patch::test_target()).unwrap();
        let root = crate::merge::patch::test_target().root(&user);

        let mut staged = StagedScripts::default();
        staged.stage(0, vec![staged_script("MECR/factions/imperialist_460", "demand = {}")]);
        // Simulating dialog cancel: `staged` is simply dropped without calling `commit_save`.
        assert_eq!(staged.scripts().len(), 1);
        drop(staged);

        let script_path = "common/inline_scripts/MECR/factions/imperialist_460.txt";
        assert!(!root.join(script_path).exists(), "cancel must not write script file");
        assert!(patch.get_file(script_path).is_none(), "cancel must not add manifest entry");
        let _ = std::fs::remove_dir_all(&user);
    }

    #[test]
    fn staged_scripts_commit_in_order_on_save() {
        use std::cell::RefCell;

        let user = std::env::temp_dir().join(format!("drukhal-file-merge-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&user);
        let patch = RefCell::new(crate::merge::patch::Patch::open(&user, &crate::merge::patch::test_target()).unwrap());
        let root = crate::merge::patch::test_target().root(&user);

        let mut staged = StagedScripts::default();
        staged.stage(0, vec![staged_script("MECR/factions/a", "demand = { value = 1 }")]);
        staged.stage(1, vec![staged_script("MECR/factions/b", "demand = { value = 2 }")]);

        let merged_path = "common/pop_faction_types/00_factions.txt";
        let merged_text = "imperialist = { inline_script = { script = MECR/factions/a } }\nisolationist = { inline_script = { script = MECR/factions/b } }\n";

        let log: RefCell<Vec<String>> = RefCell::default();
        commit_save(
            merged_path,
            merged_text,
            &staged,
            |name, script, prints| {
                log.borrow_mut().push(format!("save_script:{name}"));
                let rel = crate::merge::inline_scripts::file_path(name).unwrap();
                patch
                    .borrow_mut()
                    .save_file(&user, None, &rel, script.as_bytes(), prints)
                    .map_err(|e| e.to_string())
            },
            |contents| {
                log.borrow_mut().push("save_file".into());
                patch
                    .borrow_mut()
                    .save_file(&user, None, merged_path, contents.as_bytes(), vec![])
                    .map_err(|e| e.to_string())
            },
            |path, names| {
                log.borrow_mut().push(format!("set_file_scripts:{path}:{}", names.join(",")));
                patch.borrow_mut().set_file_scripts(path, names).map_err(|e| e.to_string())
            },
        )
        .unwrap();

        assert_eq!(
            *log.borrow(),
            vec![
                "save_script:MECR/factions/a",
                "save_script:MECR/factions/b",
                "save_file",
                "set_file_scripts:common/pop_faction_types/00_factions.txt:MECR/factions/a,MECR/factions/b",
            ],
            "scripts must be written before the file, and recorded afterwards"
        );
        assert!(root.join("common/inline_scripts/MECR/factions/a.txt").is_file());
        assert!(root.join("common/inline_scripts/MECR/factions/b.txt").is_file());
        assert!(root.join(merged_path).is_file());
        assert_eq!(
            patch.borrow().get_file(merged_path).unwrap().scripts,
            vec!["MECR/factions/a".to_owned(), "MECR/factions/b".to_owned()]
        );
        let _ = std::fs::remove_dir_all(&user);
    }

    #[test]
    fn staged_scripts_unstage_per_item_dedup_and_abort_on_invalid_file() {
        use std::cell::Cell;

        let mut staged = StagedScripts::default();
        staged.stage(0, vec![staged_script("shared/x", "a = 1"), staged_script("only/zero", "z = 0")]);
        staged.stage(1, vec![staged_script("Shared/X", "a = 2")]);

        // Unstaging item 0 drops `only/zero` while keeping item 1's `Shared/X`.
        staged.unstage(0);
        let kept = staged.scripts();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].name, "Shared/X");
        assert_eq!(kept[0].script, "a = 2");

        // Invalid file syntax aborts before any callback runs.
        let wrote = Cell::new(false);
        let err = commit_save(
            "common/buildings/00.txt",
            "broken = { unclosed",
            &staged,
            |_, _, _| {
                wrote.set(true);
                Ok(())
            },
            |_| {
                wrote.set(true);
                Ok(())
            },
            |_, _| {
                wrote.set(true);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.contains("syntax error"), "{err}");
        assert!(!wrote.get(), "validation failure must not touch scripts or files");

        // Without any AI merge, `set_file_scripts` is skipped on save.
        let untouched = StagedScripts::default();
        let mut set_called = false;
        commit_save(
            "common/buildings/00.txt",
            "b = { cost = 10 }",
            &untouched,
            |_, _, _| Ok(()),
            |_| Ok(()),
            |_, _| {
                set_called = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(!set_called);
    }

    #[test]
    fn nested_keys_and_values_compare_case_sensitively_and_asset_files_split() {
        // Nested key/value case differences are treated as real edits, not Status::Same.
        let vanilla = "my_fx = {\n\tfoo = bar\n\tmyeffect = yes\n}";
        let mod_a = v("Mod A", "my_fx = {\n\tFOO = bar\n\tMyEffect = yes\n}");
        let mod_b = v("Mod B", vanilla);
        let p = plan("common/scripted_effects/a.txt", Some(vanilla), &[mod_a.clone(), mod_b]).unwrap();
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].status, Status::OneChange("Mod A".into()), "{:?}", p.items[0].status);

        let mod_c = v("Mod C", "my_fx = {\n\tfoo = baz\n\tmyeffect = yes\n}");
        let p_conflict = plan("common/scripted_effects/a.txt", Some(vanilla), &[mod_a, mod_c]).unwrap();
        assert_eq!(p_conflict.items.len(), 1);
        assert!(
            matches!(p_conflict.items[0].status, Status::Conflict { .. }),
            "{:?}",
            p_conflict.items[0].status
        );

        // `.asset` files are mergeable/splittable and distinct-cased entities do not collapse.
        assert!(mergeable("gfx/models/ships/test.asset"));
        assert!(can_split("gfx/models/ships/test.asset"));
        let asset_text = "entity = { name = \"my_entity\" }\nentity = { name = \"MY_ENTITY\" }";
        let asset_plan = plan("gfx/models/ships/test.asset", None, &[v("A", asset_text), v("B", asset_text)]).unwrap();
        let keys: Vec<&str> = asset_plan.items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, ["entity my_entity", "entity MY_ENTITY"]);

        // Two top-level keys differing only in case do not falsely collide.
        let traits_text = "my_trait = { cost = 1 }\nMY_TRAIT = { cost = 2 }";
        let traits_plan = plan("common/traits/t.txt", None, &[v("A", traits_text), v("B", traits_text)]).unwrap();
        let trait_keys: Vec<&str> = traits_plan.items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(trait_keys, ["my_trait", "MY_TRAIT"]);
    }
}
