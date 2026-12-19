//! Static override script-impact analyzer: detects broken references,
//! dropped flag/variable/event producers, overridden mod dependencies, and
//! missing inline script or technology references across active mods.
//!
//! Adapted from Codex: Stellaris `validate/script_impact.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::conflicts::{self, Definition, ObjectConflict, Reason};
use super::scan::Analysis;
use super::source;
use crate::paradox::script::{self, SpanToken, TokenKind};

/// Maximum findings stored in [`ImpactReport::findings`] (totals and groups
/// are computed over all findings before capping).
pub const MAX_FINDINGS: usize = 500;
const MAX_SAMPLE_CALL_SITES: usize = 5;
const MAX_GROUP_SYMBOLS: usize = 20;

const CLAUSEWITZ_ROOTS: &[&str] = &["common/", "events/"];

const SKIP_LITERALS: &[&str] = &["yes", "no", "none", "all", "or", "nor", "and", "not", "random_common", "all_negative"];

const TYPED_REF_KEYS: &[(&str, &str)] = &[
    ("has_technology", "common/technology"),
    ("give_technology", "common/technology"),
    ("has_building", "common/buildings"),
    ("add_building", "common/buildings"),
    ("has_civic", "common/governments/civics"),
    ("has_valid_civic", "common/governments/civics"),
    ("has_trait", "common/traits"),
    ("add_trait", "common/traits"),
    ("remove_trait", "common/traits"),
    ("has_tradition", "common/traditions"),
    ("has_ascension_perk", "common/ascension_perks"),
    ("has_edict", "common/edicts"),
    ("has_district", "common/districts"),
];

/// Category of static override impact finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImpactKind {
    MissingReference,
    BrokenReference,
    DroppedProducer,
    OverriddenDependency,
}

impl ImpactKind {
    pub fn slug(self) -> &'static str {
        match self {
            ImpactKind::MissingReference => "missing_reference",
            ImpactKind::BrokenReference => "broken_reference",
            ImpactKind::DroppedProducer => "dropped_producer",
            ImpactKind::OverriddenDependency => "overridden_dependency",
        }
    }

    pub fn index(self) -> usize {
        match self {
            ImpactKind::MissingReference => 0,
            ImpactKind::BrokenReference => 1,
            ImpactKind::DroppedProducer => 2,
            ImpactKind::OverriddenDependency => 3,
        }
    }
}

/// Severity of an [`ImpactFinding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImpactSeverity {
    Error,
    Warning,
    Info,
}

/// One script reference or call site citing an affected symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSite {
    pub mod_idx: usize,
    pub mod_name: String,
    pub file: String,
    pub line: usize,
    pub snippet: String,
}

/// A single static impact finding produced by [`analyze`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImpactFinding {
    pub id: String,
    pub evidence_hash: String,
    pub kind: ImpactKind,
    pub severity: ImpactSeverity,
    pub symbol: String,
    pub symbol_category: String,
    pub summary: String,
    pub detail: String,
    pub affected_mod: String,
    pub overridden_by: Vec<String>,
    pub conflict_category: String,
    pub conflict_key: String,
    /// Set for Tier-1 file override findings so the UI can jump to `Item::File`.
    pub conflict_file: Option<String>,
    pub call_sites: Vec<CallSite>,
    pub total_call_sites: usize,
}

impl ImpactFinding {
    /// Settings key binding an ignore entry to this finding's id and evidence.
    pub fn ignore_key(&self) -> String {
        format!("script-impact:{}:{}", self.id, self.evidence_hash)
    }
}

/// Collapsible summary grouping findings for one conflict or mod override pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideGroup {
    pub conflict_category: String,
    pub conflict_key: String,
    pub winner_mod: String,
    pub overridden_mods: Vec<String>,
    pub symbols: Vec<String>,
    pub finding_count: usize,
    pub high_severity_count: usize,
}

/// Result of running [`analyze`] on a conflict [`Analysis`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImpactReport {
    pub scanned_files: usize,
    pub total_findings: usize,
    pub truncated: bool,
    /// Counts ordered by [`ImpactKind::index`]:
    /// `[MissingReference, BrokenReference, DroppedProducer, OverriddenDependency]`.
    pub counts_by_kind: [usize; 4],
    pub groups: Vec<OverrideGroup>,
    pub findings: Vec<ImpactFinding>,
}

impl ImpactReport {
    /// Counts findings that are not matched by an evidence-bound key in `ignored`.
    pub fn active_count(&self, ignored: &BTreeSet<String>) -> usize {
        self.findings.iter().filter(|f| !ignored.contains(&f.ignore_key())).count()
    }
}

fn sha256_16(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn finding_id(kind: ImpactKind, symbol_category: &str, symbol: &str, conflict_key: &str, affected: &str, winner: &str) -> String {
    sha256_16(&format!("{}:{symbol_category}:{symbol}:{conflict_key}:{affected}:{winner}", kind.slug()))
}

/// Computes the evidence hash binding an ignore entry to a finding's id and call-site count.
pub fn evidence_hash(id: &str, call_site_count: usize) -> String {
    sha256_16(&format!("{id}|{call_site_count}"))
}

fn should_skip_token(val: &str) -> bool {
    val.is_empty() || val.contains('$') || val.starts_with('@') || SKIP_LITERALS.contains(&val.to_ascii_lowercase().as_str())
}

fn is_clausewitz_txt(path: &str) -> bool {
    let lc = path.to_ascii_lowercase();
    lc.ends_with(".txt") && CLAUSEWITZ_ROOTS.iter().any(|r| lc.starts_with(r))
}

fn is_excluded_relpath(path: &str) -> bool {
    let lc = path.trim_start_matches('/').to_ascii_lowercase();
    lc.starts_with("localisation/") || lc.starts_with("common/inline_scripts/")
}

fn is_event_key(key: &str) -> bool {
    let lc = key.to_ascii_lowercase();
    lc == "event" || lc.ends_with("_event")
}

fn is_string_tok(kind: TokenKind) -> bool {
    matches!(kind, TokenKind::Atom | TokenKind::Quoted)
}

fn typed_ref_category(key_low: &str) -> Option<&'static str> {
    TYPED_REF_KEYS.iter().find_map(|(k, cat)| (*k == key_low).then_some(*cat))
}

fn extract_child_scalar(tokens: &[SpanToken], open_idx: usize, close_idx: usize, target_key: &str) -> Option<(String, usize)> {
    let mut depth = 0usize;
    let mut i = open_idx + 1;
    while i < close_idx {
        match tokens[i].kind {
            TokenKind::Open => depth += 1,
            TokenKind::Close => depth = depth.saturating_sub(1),
            _ if depth == 0
                && is_string_tok(tokens[i].kind)
                && tokens[i].value.eq_ignore_ascii_case(target_key)
                && i + 2 < close_idx
                && matches!(tokens[i + 1].kind, TokenKind::Op(_))
                && is_string_tok(tokens[i + 2].kind) =>
            {
                return Some((tokens[i + 2].value.clone(), tokens[i + 2].line));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn byte_to_line(text: &str, byte_offset: usize) -> usize {
    let end = byte_offset.min(text.len());
    text.as_bytes()[..end].iter().filter(|&&b| b == b'\n').count() + 1
}

struct FileCache<'a> {
    analysis: &'a Analysis,
    texts: HashMap<(usize, String), String>,
    lines: HashMap<(usize, String), Vec<String>>,
    tokens: HashMap<(usize, String), Vec<SpanToken>>,
    object_spans: HashMap<(usize, String), HashMap<String, (usize, usize)>>,
}

impl<'a> FileCache<'a> {
    fn new(analysis: &'a Analysis) -> Self {
        Self {
            analysis,
            texts: HashMap::new(),
            lines: HashMap::new(),
            tokens: HashMap::new(),
            object_spans: HashMap::new(),
        }
    }

    fn text(&mut self, mod_idx: usize, relpath: &str) -> &str {
        let key = (mod_idx, conflicts::vfs_path_key(relpath));
        if !self.texts.contains_key(&key) {
            let content = self
                .analysis
                .roots
                .get(mod_idx)
                .and_then(Option::as_deref)
                .and_then(|root| source::contained(root, relpath))
                .and_then(|path| std::fs::read(&path).ok())
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default();
            self.texts.insert(key.clone(), content);
        }
        self.texts.get(&key).map_or("", String::as_str)
    }

    fn lines(&mut self, mod_idx: usize, relpath: &str) -> &[String] {
        let key = (mod_idx, conflicts::vfs_path_key(relpath));
        if !self.lines.contains_key(&key) {
            let ls: Vec<String> = self.text(mod_idx, relpath).lines().map(str::to_owned).collect();
            self.lines.insert(key.clone(), ls);
        }
        self.lines.get(&key).map_or(&[], Vec::as_slice)
    }

    fn tokens(&mut self, mod_idx: usize, relpath: &str) -> &[SpanToken] {
        let key = (mod_idx, conflicts::vfs_path_key(relpath));
        if !self.tokens.contains_key(&key) {
            let text = self.text(mod_idx, relpath).to_owned();
            let toks = script::tokenize_spans(&text).unwrap_or_default();
            self.tokens.insert(key.clone(), toks);
        }
        self.tokens.get(&key).map_or(&[], Vec::as_slice)
    }

    fn object_line_span(&mut self, mod_idx: usize, category: &str, relpath: &str, obj_key: &str) -> Option<(usize, usize)> {
        let key = (mod_idx, conflicts::vfs_path_key(relpath));
        if !self.object_spans.contains_key(&key) {
            let text = self.text(mod_idx, relpath).to_owned();
            let mut spans = HashMap::new();
            if let Ok(parsed) = script::parse_with_spans(&text) {
                for (entry, range) in parsed {
                    if let Some(k) = conflicts::object_key_for_entry(category, &entry) {
                        let start_line = byte_to_line(&text, range.start);
                        let end_line = byte_to_line(&text, range.end.saturating_sub(1).max(range.start));
                        spans.entry(k).or_insert((start_line, end_line));
                    }
                }
            }
            self.object_spans.insert(key.clone(), spans);
        }
        self.object_spans.get(&key)?.get(obj_key).copied()
    }

    fn block_tokens(&mut self, mod_idx: usize, category: &str, relpath: &str, obj_key: &str) -> Vec<SpanToken> {
        let span = self.object_line_span(mod_idx, category, relpath, obj_key);
        let toks = self.tokens(mod_idx, relpath);
        match span {
            Some((s, e)) => toks.iter().filter(|t| t.line >= s && t.line <= e).cloned().collect(),
            None => Vec::new(),
        }
    }

    fn call_site(&mut self, mod_idx: usize, relpath: &str, line: usize) -> CallSite {
        let snippet = self
            .lines(mod_idx, relpath)
            .get(line.saturating_sub(1))
            .map(|l| l.trim().chars().take(160).collect())
            .unwrap_or_default();
        let mod_name = self.analysis.names.get(mod_idx).cloned().unwrap_or_default();
        CallSite {
            mod_idx,
            mod_name,
            file: relpath.to_owned(),
            line,
            snippet,
        }
    }
}

#[derive(Debug, Default)]
struct ModRefs {
    typed_refs: HashMap<(String, String), Vec<CallSite>>,
    atom_calls: HashMap<String, Vec<CallSite>>,
    flag_consumers: HashMap<String, Vec<CallSite>>,
    var_consumers: HashMap<String, Vec<CallSite>>,
    tech_calls: HashMap<String, Vec<CallSite>>,
    surviving_producers: HashSet<(String, String)>,
}

fn extract_producers(tokens: &[SpanToken]) -> HashMap<(String, String), usize> {
    let mut producers = HashMap::new();
    let n = tokens.len();
    let mut i = 0usize;
    while i < n {
        if !is_string_tok(tokens[i].kind) || i + 2 >= n || !matches!(tokens[i + 1].kind, TokenKind::Op(_)) {
            i += 1;
            continue;
        }
        let key_low = tokens[i].value.to_ascii_lowercase();
        let val = &tokens[i + 2];

        if key_low.starts_with("set_") && key_low.ends_with("_flag") {
            if is_string_tok(val.kind) {
                if !should_skip_token(&val.value) {
                    producers.entry(("flag".to_owned(), val.value.clone())).or_insert(val.line);
                }
                i += 3;
                continue;
            }
            if val.kind == TokenKind::Open
                && let Some(close) = script::find_matching_close(tokens, i + 2)
            {
                if let Some((sym, line)) = extract_child_scalar(tokens, i + 2, close, "flag")
                    && !should_skip_token(&sym)
                {
                    producers.entry(("flag".to_owned(), sym)).or_insert(line);
                }
                i += 3;
                continue;
            }
        }

        if matches!(key_low.as_str(), "set_variable" | "change_variable")
            && val.kind == TokenKind::Open
            && let Some(close) = script::find_matching_close(tokens, i + 2)
        {
            if let Some((sym, line)) = extract_child_scalar(tokens, i + 2, close, "which")
                && !should_skip_token(&sym)
            {
                producers.entry(("var".to_owned(), sym)).or_insert(line);
            }
            i += 3;
            continue;
        }

        if is_event_key(&key_low)
            && val.kind == TokenKind::Open
            && let Some(close) = script::find_matching_close(tokens, i + 2)
        {
            if let Some((sym, line)) = extract_child_scalar(tokens, i + 2, close, "id")
                && !should_skip_token(&sym)
            {
                producers.entry(("event".to_owned(), sym)).or_insert(line);
            }
            i += 3;
            continue;
        }

        i += 1;
    }
    producers
}

fn scan_file_refs(cache: &mut FileCache<'_>, mod_idx: usize, relpath: &str, refs: &mut ModRefs, overridden_ranges: &[(usize, usize)]) -> Vec<(String, usize)> {
    let tokens = cache.tokens(mod_idx, relpath).to_vec();
    if overridden_ranges.is_empty() {
        refs.surviving_producers.extend(extract_producers(&tokens).into_keys());
    } else {
        let surviving: Vec<SpanToken> = tokens
            .iter()
            .filter(|t| !overridden_ranges.iter().any(|&(s, e)| t.line >= s && t.line <= e))
            .cloned()
            .collect();
        refs.surviving_producers.extend(extract_producers(&surviving).into_keys());
    }

    let mut depths = vec![0usize; tokens.len()];
    let mut d = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        depths[idx] = d;
        match tok.kind {
            TokenKind::Open => d += 1,
            TokenKind::Close => d = d.saturating_sub(1),
            _ => {}
        }
    }

    let mut inline_calls = Vec::new();
    let n = tokens.len();
    let mut i = 0usize;
    while i < n {
        if !is_string_tok(tokens[i].kind) || i + 2 >= n || !matches!(tokens[i + 1].kind, TokenKind::Op(_)) {
            i += 1;
            continue;
        }
        let key_raw = &tokens[i].value;
        let key_low = key_raw.to_ascii_lowercase();
        let val = &tokens[i + 2];

        if key_low == "inline_script" {
            if is_string_tok(val.kind) {
                if !should_skip_token(&val.value) {
                    inline_calls.push((val.value.clone(), val.line));
                }
                i += 3;
                continue;
            }
            if val.kind == TokenKind::Open
                && let Some(close) = script::find_matching_close(&tokens, i + 2)
            {
                if let Some((sym, line)) = extract_child_scalar(&tokens, i + 2, close, "script")
                    && !should_skip_token(&sym)
                {
                    inline_calls.push((sym, line));
                }
                i += 3;
                continue;
            }
        }

        if key_low == "prerequisites"
            && val.kind == TokenKind::Open
            && let Some(close) = script::find_matching_close(&tokens, i + 2)
        {
            let mut j = i + 3;
            while j < close {
                let inner = &tokens[j];
                if is_string_tok(inner.kind) && (j + 1 >= close || !matches!(tokens[j + 1].kind, TokenKind::Op(_))) && !should_skip_token(&inner.value) {
                    let site = cache.call_site(mod_idx, relpath, inner.line);
                    refs.typed_refs
                        .entry(("common/technology".to_owned(), inner.value.clone()))
                        .or_default()
                        .push(site.clone());
                    refs.tech_calls.entry(inner.value.clone()).or_default().push(site);
                }
                j += 1;
            }
            i = close + 1;
            continue;
        }

        if key_low == "give_technology" {
            if is_string_tok(val.kind) {
                if !should_skip_token(&val.value) {
                    let site = cache.call_site(mod_idx, relpath, val.line);
                    refs.typed_refs
                        .entry(("common/technology".to_owned(), val.value.clone()))
                        .or_default()
                        .push(site.clone());
                    refs.tech_calls.entry(val.value.clone()).or_default().push(site);
                }
                i += 3;
                continue;
            }
            if val.kind == TokenKind::Open
                && let Some(close) = script::find_matching_close(&tokens, i + 2)
            {
                if let Some((sym, line)) = extract_child_scalar(&tokens, i + 2, close, "tech")
                    && !should_skip_token(&sym)
                {
                    let site = cache.call_site(mod_idx, relpath, line);
                    refs.typed_refs
                        .entry(("common/technology".to_owned(), sym.clone()))
                        .or_default()
                        .push(site.clone());
                    refs.tech_calls.entry(sym).or_default().push(site);
                }
                i += 3;
                continue;
            }
        }

        if let Some(cat) = typed_ref_category(&key_low) {
            if is_string_tok(val.kind) && !should_skip_token(&val.value) {
                let site = cache.call_site(mod_idx, relpath, val.line);
                refs.typed_refs.entry((cat.to_owned(), val.value.clone())).or_default().push(site.clone());
                if cat == "common/technology" {
                    refs.tech_calls.entry(val.value.clone()).or_default().push(site);
                }
            }
            i += 3;
            continue;
        }

        if is_event_key(&key_low)
            && val.kind == TokenKind::Open
            && let Some(close) = script::find_matching_close(&tokens, i + 2)
        {
            if let Some((sym, line)) = extract_child_scalar(&tokens, i + 2, close, "id")
                && !should_skip_token(&sym)
            {
                let site = cache.call_site(mod_idx, relpath, line);
                refs.typed_refs.entry(("events".to_owned(), sym)).or_default().push(site);
            }
            i += 3;
            continue;
        }

        if key_low.starts_with("has_") && key_low.ends_with("_flag") {
            if is_string_tok(val.kind) {
                if !should_skip_token(&val.value) {
                    let site = cache.call_site(mod_idx, relpath, val.line);
                    refs.flag_consumers.entry(val.value.clone()).or_default().push(site);
                }
                i += 3;
                continue;
            }
            if val.kind == TokenKind::Open
                && let Some(close) = script::find_matching_close(&tokens, i + 2)
            {
                if let Some((sym, line)) = extract_child_scalar(&tokens, i + 2, close, "flag")
                    && !should_skip_token(&sym)
                {
                    let site = cache.call_site(mod_idx, relpath, line);
                    refs.flag_consumers.entry(sym).or_default().push(site);
                }
                i += 3;
                continue;
            }
        }

        if key_low == "is_variable_set" && is_string_tok(val.kind) {
            if !should_skip_token(&val.value) {
                let site = cache.call_site(mod_idx, relpath, val.line);
                refs.var_consumers.entry(val.value.clone()).or_default().push(site);
            }
            i += 3;
            continue;
        }

        if key_low == "check_variable"
            && val.kind == TokenKind::Open
            && let Some(close) = script::find_matching_close(&tokens, i + 2)
        {
            if let Some((sym, line)) = extract_child_scalar(&tokens, i + 2, close, "which")
                && !should_skip_token(&sym)
            {
                let site = cache.call_site(mod_idx, relpath, line);
                refs.var_consumers.entry(sym).or_default().push(site);
            }
            i += 3;
            continue;
        }

        if depths[i] > 0
            && tokens[i].kind == TokenKind::Atom
            && !should_skip_token(key_raw)
            && ((val.kind == TokenKind::Atom && matches!(val.value.to_ascii_lowercase().as_str(), "yes" | "no")) || val.kind == TokenKind::Open)
        {
            let site = cache.call_site(mod_idx, relpath, tokens[i].line);
            refs.atom_calls.entry(key_raw.clone()).or_default().push(site);
        }

        i += 1;
    }
    inline_calls
}

fn collect_vanilla_keys(game_dir: &Path, sub: &str, category: &str) -> HashSet<String> {
    let mut keys = HashSet::new();
    let dir = game_dir.join(sub);
    if !dir.is_dir() {
        return keys;
    }
    let mut stack = vec![dir];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&cur) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")) {
                if category == "common/inline_scripts" {
                    if let Ok(rel) = path.strip_prefix(game_dir.join("common/inline_scripts")) {
                        let s = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
                        keys.insert(s.strip_suffix(".txt").unwrap_or(&s).to_owned());
                    }
                    continue;
                }
                if let Ok(bytes) = std::fs::read(&path) {
                    let text = String::from_utf8_lossy(&bytes);
                    if let Ok(parsed) = script::parse(&text) {
                        for entry in parsed {
                            if let Some(k) = conflicts::object_key_for_entry(category, &entry) {
                                keys.insert(k);
                            }
                        }
                    }
                }
            }
        }
    }
    keys
}

fn file_category(relpath: &str) -> String {
    let norm = relpath.replace('\\', "/");
    let norm = norm.trim_start_matches('/');
    if let Some((dir, _)) = norm.rsplit_once('/') {
        dir.to_owned()
    } else {
        String::new()
    }
}

fn winning_objects_map(analysis: &Analysis) -> HashMap<(String, String), Definition> {
    let mut map = HashMap::new();
    for ((cat, key), defs) in &analysis.report.defined {
        let active_defs: Vec<Definition> = defs
            .iter()
            .filter(|def| {
                if def.file.is_empty() {
                    return true;
                }
                analysis
                    .report
                    .shippers
                    .get(&conflicts::vfs_path_key(&def.file))
                    .and_then(|s| s.last())
                    .is_none_or(|&(win_mod, _)| win_mod == def.mod_position)
            })
            .cloned()
            .collect();
        if active_defs.is_empty() {
            continue;
        }
        let conflict = ObjectConflict {
            category: cat.clone(),
            key: key.clone(),
            definitions: active_defs,
        };
        if let Some((idx, _)) = conflict.winner() {
            map.insert((cat.clone(), key.clone()), conflict.definitions[idx].clone());
        }
    }
    map
}

fn select_strongest_loser<'a>(defs: &[&'a Definition], category: &str) -> &'a Definition {
    let fios = conflicts::is_fios(category);
    if fios {
        defs.iter()
            .copied()
            .min_by(|a, b| {
                conflicts::file_stem(&a.file)
                    .cmp(conflicts::file_stem(&b.file))
                    .then_with(|| b.mod_position.cmp(&a.mod_position))
            })
            .unwrap()
    } else {
        defs.iter()
            .copied()
            .max_by(|a, b| {
                conflicts::file_stem(&a.file)
                    .cmp(conflicts::file_stem(&b.file))
                    .then_with(|| a.mod_position.cmp(&b.mod_position))
            })
            .unwrap()
    }
}

fn normalize_inline_name(raw: &str) -> String {
    let norm = raw.replace('\\', "/").trim_matches('/').to_ascii_lowercase();
    norm.strip_suffix(".txt").unwrap_or(&norm).to_owned()
}

#[derive(Default)]
struct GroupAcc {
    symbols: Vec<String>,
    overridden: BTreeSet<String>,
    count: usize,
    high: usize,
}

fn build_override_groups(findings: &[ImpactFinding]) -> Vec<OverrideGroup> {
    let mut grouped: BTreeMap<(String, String, String), GroupAcc> = BTreeMap::new();
    for f in findings {
        let winner = f.overridden_by.first().cloned().unwrap_or_default();
        let entry = grouped.entry((f.conflict_category.clone(), f.conflict_key.clone(), winner)).or_default();
        if !f.affected_mod.is_empty() && !entry.overridden.contains(&f.affected_mod) {
            entry.overridden.insert(f.affected_mod.clone());
        }
        if entry.symbols.len() < MAX_GROUP_SYMBOLS && !entry.symbols.contains(&f.symbol) {
            entry.symbols.push(f.symbol.clone());
        }
        entry.count += 1;
        if f.severity <= ImpactSeverity::Warning {
            entry.high += 1;
        }
    }
    let mut groups: Vec<OverrideGroup> = grouped
        .into_iter()
        .map(|((cat, key, winner), acc)| OverrideGroup {
            conflict_category: cat,
            conflict_key: key,
            winner_mod: winner,
            overridden_mods: acc.overridden.into_iter().collect(),
            symbols: acc.symbols,
            finding_count: acc.count,
            high_severity_count: acc.high,
        })
        .collect();
    groups.sort_by(|a, b| {
        b.high_severity_count
            .cmp(&a.high_severity_count)
            .then_with(|| b.finding_count.cmp(&a.finding_count))
            .then_with(|| a.conflict_key.cmp(&b.conflict_key))
    });
    groups
}

/// Analyzes active mod scripts and conflicts in `analysis` for static
/// override breakage, dropped flag/variable/event producers, overridden
/// dependencies, and missing inline script / technology references.
pub fn analyze(analysis: &Analysis, game_dir: Option<&Path>) -> ImpactReport {
    let mut cache = FileCache::new(analysis);
    let winning_objects = winning_objects_map(analysis);

    let mut vanilla_by_cat: HashMap<String, HashSet<String>> = HashMap::new();
    let vanilla_tech = game_dir
        .map(|d| collect_vanilla_keys(d, "common/technology", "common/technology"))
        .unwrap_or_default();
    let vanilla_inline = game_dir
        .map(|d| collect_vanilla_keys(d, "common/inline_scripts", "common/inline_scripts"))
        .unwrap_or_default();
    let vanilla_events = game_dir.map(|d| collect_vanilla_keys(d, "events", "events")).unwrap_or_default();
    vanilla_by_cat.insert("common/technology".to_owned(), vanilla_tech.clone());
    vanilla_by_cat.insert("events".to_owned(), vanilla_events.clone());

    // Collect active files (last shipper wins at the VFS layer).
    let mut active_files: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for (vfs_key, shippers) in &analysis.report.shippers {
        if let Some((mod_idx, rel)) = shippers.last() {
            active_files.insert(vfs_key.clone(), (*mod_idx, rel.clone()));
        }
    }

    // Build overridden object line ranges so surviving producers exclude losing blocks.
    let mut overridden_ranges: HashMap<(usize, String), Vec<(usize, usize)>> = HashMap::new();
    for obj in &analysis.report.objects {
        if conflicts::repeats_across_files(&obj.category) {
            continue;
        }
        let Some((win_idx, _)) = obj.winner() else { continue };
        let winner_pos = obj.definitions[win_idx].mod_position;
        for (idx, def) in obj.definitions.iter().enumerate() {
            if idx != win_idx
                && def.mod_position != winner_pos
                && let Some(span) = cache.object_line_span(def.mod_position, &obj.category, &def.file, &obj.key)
            {
                overridden_ranges
                    .entry((def.mod_position, conflicts::vfs_path_key(&def.file)))
                    .or_default()
                    .push(span);
            }
        }
    }

    // 1. Scan active Clausewitz `.txt` files with BFS traversal of `common/inline_scripts/`.
    let mut mod_refs: HashMap<usize, ModRefs> = HashMap::new();
    let mut missing_inline_sites: HashMap<(usize, String), Vec<CallSite>> = HashMap::new();
    let mut visited_files: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(usize, String)> = VecDeque::new();
    let mut scanned_files = 0usize;

    for (vfs_key, (mod_idx, rel)) in &active_files {
        if !is_clausewitz_txt(rel) || is_excluded_relpath(rel) {
            continue;
        }
        visited_files.insert(vfs_key.clone());
        queue.push_back((*mod_idx, rel.clone()));
    }

    while let Some((mod_idx, rel)) = queue.pop_front() {
        scanned_files += 1;
        let vfs_key = conflicts::vfs_path_key(&rel);
        let ranges = overridden_ranges.get(&(mod_idx, vfs_key)).map(Vec::as_slice).unwrap_or(&[]);
        let refs = mod_refs.entry(mod_idx).or_default();
        let inline_calls = scan_file_refs(&mut cache, mod_idx, &rel, refs, ranges);

        for (raw_inline, line) in inline_calls {
            let norm_inline = normalize_inline_name(&raw_inline);
            let target_rel = format!("common/inline_scripts/{norm_inline}.txt");
            let target_key = conflicts::vfs_path_key(&target_rel);
            if let Some(&(t_mod, ref t_rel)) = active_files.get(&target_key) {
                if visited_files.insert(target_key) {
                    queue.push_back((t_mod, t_rel.clone()));
                }
            } else if !vanilla_inline.contains(&norm_inline) {
                let site = cache.call_site(mod_idx, &rel, line);
                missing_inline_sites.entry((mod_idx, norm_inline)).or_default().push(site);
            }
        }
    }

    let mut all_findings: Vec<ImpactFinding> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut broken_tech: HashSet<(usize, String)> = HashSet::new();

    let mut push_finding = |f: ImpactFinding| {
        if seen_ids.insert(f.id.clone()) {
            all_findings.push(f);
        }
    };

    // 2. Tier-1 shadowed files: `broken_reference` and `dropped_producer`.
    for file_conflict in &analysis.report.files {
        if is_excluded_relpath(&file_conflict.path) || !is_clausewitz_txt(&file_conflict.path) {
            continue;
        }
        let Some(&winner_idx) = file_conflict.mods.last() else { continue };
        let winner_name = analysis.names.get(winner_idx).cloned().unwrap_or_default();
        let obj_category = file_category(&file_conflict.path);

        for &loser_idx in file_conflict.mods.iter().take(file_conflict.mods.len().saturating_sub(1)) {
            let loser_name = analysis.names.get(loser_idx).cloned().unwrap_or_default();
            let loser_text = cache.text(loser_idx, &file_conflict.path).to_owned();
            if loser_text.is_empty() {
                continue;
            }
            let Ok(entries) = script::parse(&loser_text) else { continue };
            let Some(refs) = mod_refs.get(&loser_idx) else { continue };

            for entry in entries {
                let Some(obj_key) = conflicts::object_key_for_entry(&obj_category, &entry) else {
                    continue;
                };
                if obj_key == "inline_script" {
                    continue;
                }
                let lookup = (obj_category.clone(), obj_key.clone());
                match winning_objects.get(&lookup) {
                    None => {
                        let mut sites = refs.typed_refs.get(&lookup).cloned().unwrap_or_default();
                        if matches!(obj_category.as_str(), "common/scripted_triggers" | "common/scripted_effects") {
                            sites.extend(refs.atom_calls.get(&obj_key).cloned().unwrap_or_default());
                        }
                        if sites.is_empty() {
                            continue;
                        }
                        if obj_category == "common/technology" {
                            broken_tech.insert((loser_idx, obj_key.clone()));
                        }
                        let id = finding_id(
                            ImpactKind::BrokenReference,
                            &obj_category,
                            &obj_key,
                            &file_conflict.path,
                            &loser_name,
                            &winner_name,
                        );
                        let total_sites = sites.len();
                        sites.truncate(MAX_SAMPLE_CALL_SITES);
                        push_finding(ImpactFinding {
                            evidence_hash: evidence_hash(&id, total_sites),
                            id,
                            kind: ImpactKind::BrokenReference,
                            severity: ImpactSeverity::Error,
                            symbol: obj_key.clone(),
                            symbol_category: obj_category.clone(),
                            summary: format!("Shadowed '{obj_key}' still referenced by {loser_name}"),
                            detail: format!(
                                "'{obj_key}' ({obj_category}) in '{}' from {loser_name} is shadowed by {winner_name} and absent from active winning objects.",
                                file_conflict.path
                            ),
                            affected_mod: loser_name.clone(),
                            overridden_by: vec![winner_name.clone()],
                            conflict_category: obj_category.clone(),
                            conflict_key: obj_key,
                            conflict_file: Some(file_conflict.path.clone()),
                            call_sites: sites,
                            total_call_sites: total_sites,
                        });
                    }
                    Some(win_def) if win_def.mod_position != loser_idx => {
                        let losing_toks = cache.block_tokens(loser_idx, &obj_category, &file_conflict.path, &obj_key);
                        let winning_toks = cache.block_tokens(win_def.mod_position, &obj_category, &win_def.file, &obj_key);
                        let win_name = analysis.names.get(win_def.mod_position).cloned().unwrap_or_default();
                        emit_dropped_producers(
                            &losing_toks,
                            &winning_toks,
                            refs,
                            &winning_objects,
                            &vanilla_events,
                            &obj_category,
                            &obj_key,
                            &file_conflict.path,
                            Some(file_conflict.path.clone()),
                            &loser_name,
                            &win_name,
                            &mut push_finding,
                        );
                    }
                    Some(_) => {}
                }
            }
        }
    }

    // 3. Tier-2 object conflicts: `dropped_producer` and `overridden_dependency`.
    for obj in &analysis.report.objects {
        if conflicts::repeats_across_files(&obj.category) || is_excluded_relpath(&format!("{}/", obj.category)) {
            continue;
        }
        let Some((win_idx, reason)) = obj.winner() else { continue };
        let _ = reason == Reason::Replace;
        let winner = &obj.definitions[win_idx];
        let winner_name = analysis.names.get(winner.mod_position).cloned().unwrap_or_default();

        let mut losing_by_mod: HashMap<usize, Vec<&Definition>> = HashMap::new();
        for (idx, def) in obj.definitions.iter().enumerate() {
            if idx != win_idx && def.mod_position != winner.mod_position {
                losing_by_mod.entry(def.mod_position).or_default().push(def);
            }
        }
        if losing_by_mod.is_empty() {
            continue;
        }

        let winning_toks = cache.block_tokens(winner.mod_position, &obj.category, &winner.file, &obj.key);
        let in_vanilla = vanilla_by_cat
            .entry(obj.category.clone())
            .or_insert_with(|| game_dir.map(|d| collect_vanilla_keys(d, &obj.category, &obj.category)).unwrap_or_default())
            .contains(&obj.key);

        for (loser_mod, defs) in losing_by_mod {
            let Some(refs) = mod_refs.get(&loser_mod) else { continue };
            let loser = select_strongest_loser(&defs, &obj.category);
            let loser_name = analysis.names.get(loser_mod).cloned().unwrap_or_default();
            let losing_toks = cache.block_tokens(loser.mod_position, &obj.category, &loser.file, &obj.key);

            emit_dropped_producers(
                &losing_toks,
                &winning_toks,
                refs,
                &winning_objects,
                &vanilla_events,
                &obj.category,
                &obj.key,
                &loser.file,
                None,
                &loser_name,
                &winner_name,
                &mut push_finding,
            );

            if !in_vanilla {
                let lookup = (obj.category.clone(), obj.key.clone());
                let mut sites = refs.typed_refs.get(&lookup).cloned().unwrap_or_default();
                if matches!(obj.category.as_str(), "common/scripted_triggers" | "common/scripted_effects") {
                    sites.extend(refs.atom_calls.get(&obj.key).cloned().unwrap_or_default());
                }
                if !sites.is_empty() {
                    let id = finding_id(ImpactKind::OverriddenDependency, &obj.category, &obj.key, &obj.key, &loser_name, &winner_name);
                    let total_sites = sites.len();
                    sites.truncate(MAX_SAMPLE_CALL_SITES);
                    push_finding(ImpactFinding {
                        evidence_hash: evidence_hash(&id, total_sites),
                        id,
                        kind: ImpactKind::OverriddenDependency,
                        severity: ImpactSeverity::Info,
                        symbol: obj.key.clone(),
                        symbol_category: obj.category.clone(),
                        summary: format!("'{}' overridden by {winner_name}", obj.key),
                        detail: format!(
                            "'{}' ({}) from {loser_name} is overridden by {winner_name} while still referenced by {loser_name}.",
                            obj.key, obj.category
                        ),
                        affected_mod: loser_name.clone(),
                        overridden_by: vec![winner_name.clone()],
                        conflict_category: obj.category.clone(),
                        conflict_key: obj.key.clone(),
                        conflict_file: None,
                        call_sites: sites,
                        total_call_sites: total_sites,
                    });
                }
            }
        }
    }

    // 4. `missing_reference` for unreachable inline scripts and undefined technologies.
    for ((mod_idx, norm_inline), mut sites) in missing_inline_sites {
        let mod_name = analysis.names.get(mod_idx).cloned().unwrap_or_default();
        let id = finding_id(ImpactKind::MissingReference, "common/inline_scripts", &norm_inline, &norm_inline, &mod_name, "");
        let total_sites = sites.len();
        sites.truncate(MAX_SAMPLE_CALL_SITES);
        push_finding(ImpactFinding {
            evidence_hash: evidence_hash(&id, total_sites),
            id,
            kind: ImpactKind::MissingReference,
            severity: ImpactSeverity::Error,
            symbol: norm_inline.clone(),
            symbol_category: "common/inline_scripts".to_owned(),
            summary: format!("Missing inline_script '{norm_inline}'"),
            detail: format!("Reachable script in {mod_name} references 'common/inline_scripts/{norm_inline}.txt', which is absent from active files."),
            affected_mod: mod_name,
            overridden_by: Vec::new(),
            conflict_category: "common/inline_scripts".to_owned(),
            conflict_key: norm_inline,
            conflict_file: None,
            call_sites: sites,
            total_call_sites: total_sites,
        });
    }

    for (&mod_idx, refs) in &mod_refs {
        let mod_name = analysis.names.get(mod_idx).cloned().unwrap_or_default();
        for (tech_id, sites) in &refs.tech_calls {
            if winning_objects.contains_key(&("common/technology".to_owned(), tech_id.clone()))
                || vanilla_tech.contains(tech_id)
                || broken_tech.contains(&(mod_idx, tech_id.clone()))
            {
                continue;
            }
            let id = finding_id(ImpactKind::MissingReference, "common/technology", tech_id, tech_id, &mod_name, "");
            let total_sites = sites.len();
            let sample = sites.iter().take(MAX_SAMPLE_CALL_SITES).cloned().collect();
            push_finding(ImpactFinding {
                evidence_hash: evidence_hash(&id, total_sites),
                id,
                kind: ImpactKind::MissingReference,
                severity: ImpactSeverity::Error,
                symbol: tech_id.clone(),
                symbol_category: "common/technology".to_owned(),
                summary: format!("Missing technology '{tech_id}'"),
                detail: format!("{mod_name} references technology '{tech_id}', which is not defined in active mods or vanilla."),
                affected_mod: mod_name.clone(),
                overridden_by: Vec::new(),
                conflict_category: "common/technology".to_owned(),
                conflict_key: tech_id.clone(),
                conflict_file: None,
                call_sites: sample,
                total_call_sites: total_sites,
            });
        }
    }

    // 5. Sort deterministically, compute pre-cap counts & override groups, then cap at MAX_FINDINGS.
    all_findings.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| b.total_call_sites.cmp(&a.total_call_sites))
            .then_with(|| a.affected_mod.cmp(&b.affected_mod))
            .then_with(|| a.symbol.cmp(&b.symbol))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut counts_by_kind = [0usize; 4];
    for f in &all_findings {
        counts_by_kind[f.kind.index()] += 1;
    }
    let groups = build_override_groups(&all_findings);
    let total_findings = all_findings.len();
    let truncated = total_findings > MAX_FINDINGS;
    all_findings.truncate(MAX_FINDINGS);

    ImpactReport {
        scanned_files,
        total_findings,
        truncated,
        counts_by_kind,
        groups,
        findings: all_findings,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_dropped_producers(
    losing_tokens: &[SpanToken],
    winning_tokens: &[SpanToken],
    refs: &ModRefs,
    winning_objects: &HashMap<(String, String), Definition>,
    vanilla_events: &HashSet<String>,
    category: &str,
    object_key: &str,
    source_file: &str,
    conflict_file: Option<String>,
    loser_name: &str,
    winner_name: &str,
    push_finding: &mut impl FnMut(ImpactFinding),
) {
    let losing = extract_producers(losing_tokens);
    let winning = extract_producers(winning_tokens);

    for ((prod_kind, prod_sym), prod_line) in losing {
        let lookup = (prod_kind.clone(), prod_sym.clone());
        if winning.contains_key(&lookup) || (matches!(prod_kind.as_str(), "flag" | "var") && refs.surviving_producers.contains(&lookup)) {
            continue;
        }
        let mut sites: Vec<CallSite> = match prod_kind.as_str() {
            "flag" => refs.flag_consumers.get(&prod_sym).cloned().unwrap_or_default(),
            "var" => refs.var_consumers.get(&prod_sym).cloned().unwrap_or_default(),
            "event" => {
                let mut ev_sites = refs.typed_refs.get(&("events".to_owned(), prod_sym.clone())).cloned().unwrap_or_default();
                let exists = winning_objects.contains_key(&("events".to_owned(), prod_sym.clone())) || vanilla_events.contains(&prod_sym);
                if ev_sites.is_empty() && !exists {
                    continue;
                }
                if ev_sites.is_empty() {
                    ev_sites.push(CallSite {
                        mod_idx: 0,
                        mod_name: loser_name.to_owned(),
                        file: source_file.to_owned(),
                        line: prod_line,
                        snippet: format!("{object_key} -> {prod_sym}"),
                    });
                }
                ev_sites
            }
            _ => continue,
        };
        if sites.is_empty() {
            continue;
        }
        let id = finding_id(ImpactKind::DroppedProducer, category, &prod_sym, object_key, loser_name, winner_name);
        let total_sites = sites.len();
        sites.truncate(MAX_SAMPLE_CALL_SITES);
        push_finding(ImpactFinding {
            evidence_hash: evidence_hash(&id, total_sites),
            id,
            kind: ImpactKind::DroppedProducer,
            severity: ImpactSeverity::Warning,
            symbol: prod_sym.clone(),
            symbol_category: category.to_owned(),
            summary: format!("Dropped {prod_kind} '{prod_sym}' in {object_key}"),
            detail: format!("'{object_key}' in {loser_name} sets {prod_kind} '{prod_sym}', which is missing from {winner_name}'s winning definition."),
            affected_mod: loser_name.to_owned(),
            overridden_by: vec![winner_name.to_owned()],
            conflict_category: category.to_owned(),
            conflict_key: object_key.to_owned(),
            conflict_file: conflict_file.clone(),
            call_sites: sites,
            total_call_sites: total_sites,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::conflicts::{self, ModInput};
    use crate::merge::scan_cache::ScanCache;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "drukhal-impact-{name}-{}-{}",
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

    fn write(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn build_analysis(mods: &[(&str, PathBuf)]) -> Analysis {
        let inputs: Vec<ModInput> = mods
            .iter()
            .map(|(_, root)| ModInput {
                root: Some(root.clone()),
                replace_path: Vec::new(),
            })
            .collect();
        let mut cache = ScanCache::default();
        let report = conflicts::analyze_cached(&inputs, None, &mut cache);
        Analysis {
            revision: 1,
            names: mods.iter().map(|(n, _)| (*n).to_owned()).collect(),
            ids: mods.iter().enumerate().map(|(i, _)| format!("mod/m{i}.mod")).collect(),
            roots: mods.iter().map(|(_, r)| Some(r.clone())).collect(),
            report,
            simple: HashMap::new(),
            depends_on: vec![BTreeSet::new(); mods.len()],
            vanilla_fios: Vec::new(),
            seconds: 0.0,
        }
    }

    #[test]
    fn detects_all_four_kinds_and_suppresses_surviving_producers() {
        let tmp = TempDir::new("all_four");
        let mod_a = tmp.path().join("mod_a");
        let mod_b = tmp.path().join("mod_b");
        let vanilla = tmp.path().join("vanilla");
        std::fs::create_dir_all(&vanilla).unwrap();

        // Mod A defines:
        // - building in shadowed file calling lost_tech (broken_reference)
        // - building calling missing_inline via inline_script (missing_reference)
        // - scripted_effect_shared setting flag_dropped and flag_kept (dropped_producer vs surviving suppression)
        // - scripted_effect_shared called by mod A (overridden_dependency)
        write(
            &mod_a,
            "common/buildings/00_shadow.txt",
            "bld_shadow = { cost = 10 inline_script = missing_sub }\n",
        );
        write(&mod_a, "common/technology/00_shadow_tech.txt", "tech_lost = { area = physics tier = 1 }\n");
        write(
            &mod_a,
            "common/scripted_effects/00_a.txt",
            "eff_shared = { set_country_flag = flag_dropped set_country_flag = flag_kept }\n",
        );
        write(
            &mod_a,
            "common/scripted_effects/00_callers.txt",
            "eff_caller = { give_technology = tech_lost eff_shared = yes if = { limit = { has_country_flag = flag_dropped has_country_flag = flag_kept } } }\n",
        );
        write(
            &mod_a,
            "common/scripted_effects/01_survive.txt",
            "eff_keep = { set_country_flag = flag_kept }\n",
        );

        // Mod B shadows 00_shadow_tech.txt (dropping tech_lost) and overrides eff_shared in 01_b.txt without flags.
        write(&mod_b, "common/technology/00_shadow_tech.txt", "tech_other = { area = physics tier = 1 }\n");
        write(&mod_b, "common/scripted_effects/01_b.txt", "eff_shared = { add_resource = { energy = 10 } }\n");

        let analysis = build_analysis(&[("Mod A", mod_a), ("Mod B", mod_b)]);
        let report = analyze(&analysis, Some(&vanilla));

        assert!(
            report.findings.iter().any(|f| f.kind == ImpactKind::BrokenReference && f.symbol == "tech_lost"),
            "{:?}",
            report.findings
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == ImpactKind::DroppedProducer && f.symbol == "flag_dropped"),
            "{:?}",
            report.findings
        );
        assert!(
            !report.findings.iter().any(|f| f.kind == ImpactKind::DroppedProducer && f.symbol == "flag_kept"),
            "surviving producer should suppress"
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == ImpactKind::OverriddenDependency && f.symbol == "eff_shared"),
            "{:?}",
            report.findings
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == ImpactKind::MissingReference && f.symbol == "missing_sub"),
            "{:?}",
            report.findings
        );
        assert!(!report.groups.is_empty());

        let f = &report.findings[0];
        assert_eq!(f.evidence_hash, evidence_hash(&f.id, f.total_call_sites));
        assert_ne!(f.evidence_hash, evidence_hash(&f.id, f.total_call_sites + 1));
    }

    #[test]
    fn bfs_follows_inline_scripts_and_reports_nested_missing_ref() {
        let tmp = TempDir::new("bfs");
        let mod_a = tmp.path().join("mod_a");
        write(&mod_a, "common/buildings/00_b.txt", "bld_x = { inline_script = outer_part }\n");
        write(&mod_a, "common/inline_scripts/outer_part.txt", "inline_script = inner_missing\n");

        let analysis = build_analysis(&[("Mod A", mod_a)]);
        let report = analyze(&analysis, None);
        assert_eq!(report.scanned_files, 2);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == ImpactKind::MissingReference && f.symbol == "inner_missing")
        );
    }

    #[test]
    fn caps_findings_at_max_while_preserving_pre_cap_totals() {
        let tmp = TempDir::new("cap");
        let mod_a = tmp.path().join("mod_a");
        let mut body = String::from("bld_many = {\n");
        for i in 0..520 {
            body.push_str(&format!("    inline_script = missing_s_{i}\n"));
        }
        body.push_str("}\n");
        write(&mod_a, "common/buildings/00_many.txt", &body);

        let analysis = build_analysis(&[("Mod A", mod_a)]);
        let report = analyze(&analysis, None);
        assert!(report.truncated);
        assert_eq!(report.total_findings, 520);
        assert_eq!(report.counts_by_kind[ImpactKind::MissingReference.index()], 520);
        assert_eq!(report.findings.len(), MAX_FINDINGS);
    }
}
