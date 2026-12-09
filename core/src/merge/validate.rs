//! Structured validation of merged Paradox scripts (both single objects and
//! whole files): syntax, undeclared scripted-effect blocks, duplicate
//! single-valued keys, per-source addition coverage, and optional script-doc
//! name checks.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::script_check::{self, Context as ScriptContext, Known};
use super::source::{self, Source};
use crate::paradox::script::{self, Entry, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemKind {
    Syntax,
    Structure,
    ScriptedEffectBlock,
    DuplicateScalarKey,
    DuplicateNamedBlock,
    DroppedAddition,
    UnknownScriptName,
    ManyDefinitions,
    DanglingReference,
    CaseMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub severity: Severity,
    pub kind: ProblemKind,
    pub message: String,
    /// Source mod label if this problem is about a dropped addition from that mod.
    pub source_label: Option<String>,
}

impl Problem {
    fn error(kind: ProblemKind, message: String) -> Self {
        Self {
            severity: Severity::Error,
            kind,
            message,
            source_label: None,
        }
    }

    fn warning(kind: ProblemKind, message: String) -> Self {
        Self {
            severity: Severity::Warning,
            kind,
            message,
            source_label: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validation {
    pub normalized: String,
    pub problems: Vec<Problem>,
}

impl Validation {
    pub fn is_ok(&self) -> bool {
        !self.problems.iter().any(|p| p.severity == Severity::Error)
    }

    pub fn errors(&self) -> impl Iterator<Item = &Problem> {
        self.problems.iter().filter(|p| p.severity == Severity::Error)
    }

    pub fn error_summary(&self) -> Option<String> {
        let errs: Vec<&str> = self.errors().map(|p| p.message.as_str()).collect();
        if errs.is_empty() { None } else { Some(errs.join("; ")) }
    }
}

/// Validates a merged single object against syntax, key uniqueness, and
/// per-source addition coverage.
#[cfg(test)]
pub fn validate_object(
    category: &str,
    key: &str,
    text: &str,
    vanilla: Option<&Source>,
    sources: &[Source],
    script_ctx: Option<(&ScriptContext, &Known)>,
) -> Validation {
    validate_object_since(category, key, text, vanilla, &[], sources, script_ctx)
}

/// As [`validate_object`]. `previous` is the object in older game versions:
/// a source line that equals one is the game's old value, not that source's
/// addition, so the merge need not keep it.
pub fn validate_object_since(
    category: &str,
    key: &str,
    text: &str,
    vanilla: Option<&Source>,
    previous: &[Source],
    sources: &[Source],
    script_ctx: Option<(&ScriptContext, &Known)>,
) -> Validation {
    validate_object_gated(category, key, text, vanilla, previous, sources, script_ctx, None)
}

/// As [`validate_object_since`]. `modern` says whether the game has optional
/// scopes (see [`super::modernize::enabled`]); `None` decides from the base
/// text and the installed game's version.
#[allow(clippy::too_many_arguments)]
pub fn validate_object_gated(
    category: &str,
    key: &str,
    text: &str,
    vanilla: Option<&Source>,
    previous: &[Source],
    sources: &[Source],
    script_ctx: Option<(&ScriptContext, &Known)>,
    modern: Option<bool>,
) -> Validation {
    let mut problems = Vec::new();
    if category == "localisation" {
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
        let name = key.split_once(':').map_or(key, |(_, k)| k);
        let normalized = match lines[..] {
            [line] => {
                let code = localisation_without_comment(line).trim();
                match code.split_once(':') {
                    Some((k, _)) if k == name => {
                        if let Some(problem) = localisation_entry_problem(code, "") {
                            problems.push(Problem::error(ProblemKind::Structure, problem));
                        }
                        if !sources.is_empty() {
                            check_localisation_color_codes(line, vanilla, previous, sources, &mut problems);
                        }
                        line.to_owned()
                    }
                    Some((k, _)) if k.eq_ignore_ascii_case(name) => {
                        problems.push(Problem::error(
                            ProblemKind::CaseMismatch,
                            tf!("Localisation key `{got}` has wrong capitalisation (expected `{name}`)", got = k, name = name),
                        ));
                        line.to_owned()
                    }
                    _ => {
                        problems.push(Problem::error(
                            ProblemKind::Structure,
                            tf!("A localisation merge must be a single line starting with `{name}:`", name = name),
                        ));
                        text.trim().to_owned()
                    }
                }
            }
            _ => {
                problems.push(Problem::error(
                    ProblemKind::Structure,
                    tf!("A localisation merge must be a single line starting with `{name}:`", name = name),
                ));
                text.trim().to_owned()
            }
        };
        return Validation { normalized, problems };
    }

    let entries = match script::parse(text) {
        Ok(e) => e,
        Err(e) => {
            problems.push(Problem::error(
                ProblemKind::Syntax,
                tf!("The merged script has a syntax error at {error}", error = e),
            ));
            return Validation {
                normalized: text.trim().to_owned(),
                problems,
            };
        }
    };

    let objects = entries
        .iter()
        .filter(|entry| match entry {
            Entry::Assign { key: entry_key, .. } => !entry_key.starts_with('@') || (key.starts_with('@') && entry_key.eq_ignore_ascii_case(key)),
            _ => false,
        })
        .count();
    if objects != 1 {
        problems.push(Problem::error(
            ProblemKind::Structure,
            tf!("The merged script must define `{key}` and nothing else", key = key),
        ));
    } else if source::extract(category, key, text).is_none() {
        problems.push(Problem::error(ProblemKind::Structure, tf!("The merged script must define `{key}`", key = key)));
    }

    let params = script_check::cached_scripted_params();
    let is_definitions = script_check::is_scripted_definitions_category(category);
    for v in script_check::find_undeclared_scripted_effect_blocks(text, &params, is_definitions) {
        problems.push(Problem::error(
            ProblemKind::ScriptedEffectBlock,
            tf!(
                "Invalid child block `{param} = {{ ... }}` inside scripted effect/trigger `{effect}` near line {line}",
                param = &v.param,
                effect = &v.effect,
                line = v.line
            ),
        ));
    }
    for v in script_check::find_scripted_param_case_mismatches(text, &params, is_definitions) {
        problems.push(Problem::error(
            ProblemKind::CaseMismatch,
            tf!(
                "Parameter `{param}` in `{effect}` has wrong capitalisation (expected `{expected}`)",
                param = &v.param,
                effect = &v.effect,
                expected = &v.expected
            ),
        ));
    }

    check_duplicate_single_valued_keys(category, &entries, &mut problems);
    check_duplicate_named_blocks(&entries, &mut problems);
    if !sources.is_empty() && objects == 1 {
        check_source_coverage(&entries, vanilla, previous, sources, modern, &mut problems);
        check_case_mismatches(text, &entries, vanilla, previous, sources, &mut problems);
        check_dangling_references(&entries, vanilla, sources, &mut problems);
        let patch_file = super::patch::file_for(category, key);
        if let Some(warning) = check_many_definitions(key, sources, Some(&patch_file)) {
            problems.push(warning);
        }
    }
    if let Some((ctx, known)) = script_ctx {
        check_unknown_script_names(ctx, known, category, text, vanilla, sources, &mut problems);
    }

    Validation {
        normalized: text.trim().to_owned(),
        problems,
    }
}

/// Validates a merged whole file against syntax, truncation, brace balance,
/// scripted-effect blocks, duplicate scalar keys, and per-source coverage.
pub fn validate_file(path: &str, text: &str, vanilla: Option<&Source>, sources: &[Source], script_ctx: Option<(&ScriptContext, &Known)>) -> Validation {
    validate_file_gated(path, text, vanilla, sources, script_ctx, None)
}

/// As [`validate_file`], with `modern` as in [`validate_object_gated`].
pub fn validate_file_gated(
    path: &str,
    text: &str,
    vanilla: Option<&Source>,
    sources: &[Source],
    script_ctx: Option<(&ScriptContext, &Known)>,
    modern: Option<bool>,
) -> Validation {
    let mut problems = Vec::new();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        problems.push(Problem::error(ProblemKind::Structure, t!("The merged script is empty")));
        return Validation {
            normalized: String::new(),
            problems,
        };
    }
    for placeholder in ["... rest of", "... remaining", "... existing", "rest of file", "remainder of file"] {
        if trimmed.to_lowercase().contains(placeholder) {
            problems.push(Problem::error(
                ProblemKind::Structure,
                format!("The merged script contains a truncation placeholder ('{placeholder}') instead of the full file"),
            ));
        }
    }
    let category = super::file_merge::category(path);
    if category == "localisation" {
        for problem in localisation_problems(text) {
            problems.push(Problem::error(ProblemKind::Structure, problem));
        }
        if !sources.is_empty() {
            check_localisation_key_cases(text, vanilla, sources, &mut problems);
            check_localisation_color_codes(text, vanilla, &[], sources, &mut problems);
        }
        if (path.ends_with(".yml") || path.to_ascii_lowercase().ends_with(".yml"))
            && super::conflicts::file_language(path).is_none()
            && super::conflicts::file_language(&path.to_ascii_lowercase()).is_some()
        {
            problems.push(Problem::warning(
                ProblemKind::CaseMismatch,
                tf!(
                    "Localisation file `{path}` has wrong language suffix capitalisation (expected lowercase `_l_<language>.yml`)",
                    path = path
                ),
            ));
        }
        return Validation {
            normalized: trimmed.to_owned(),
            problems,
        };
    }

    check_script_text(&category, text, vanilla, sources, script_ctx, modern, &mut problems);

    Validation {
        normalized: trimmed.to_owned(),
        problems,
    }
}

/// Problems in a script file saved without a merge: braces, syntax,
/// undeclared scripted-effect blocks and duplicate single-valued keys. It
/// does not look at what any mod added.
pub fn script_file_problems(category: &str, text: &str) -> Vec<Problem> {
    let mut problems = Vec::new();
    check_script_text(category, text, None, &[], None, None, &mut problems);
    problems
}

fn check_script_text(
    category: &str,
    text: &str,
    vanilla: Option<&Source>,
    sources: &[Source],
    script_ctx: Option<(&ScriptContext, &Known)>,
    modern: Option<bool>,
    problems: &mut Vec<Problem>,
) {
    let mut depth: i32 = 0;
    let mut in_quote = false;
    let mut in_comment = false;
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quote && !in_comment => escaped = true,
            '\n' | '\r' => in_comment = false,
            '#' if !in_quote => in_comment = true,
            '"' if !in_comment => in_quote = !in_quote,
            '{' if !in_quote && !in_comment => depth += 1,
            '}' if !in_quote && !in_comment => {
                depth -= 1;
                if depth < 0 {
                    problems.push(Problem::error(
                        ProblemKind::Syntax,
                        t!("The merged script has an unexpected closing brace `}` before an opening brace"),
                    ));
                    return;
                }
            }
            _ => {}
        }
    }
    if depth > 0 {
        problems.push(Problem::error(
            ProblemKind::Syntax,
            tf!("The merged script is missing {depth} closing brace `}}`", depth = depth),
        ));
        return;
    }

    match script::parse(text) {
        Ok(entries) => {
            let params = script_check::cached_scripted_params();
            let is_definitions = script_check::is_scripted_definitions_category(category);
            for v in script_check::find_undeclared_scripted_effect_blocks(text, &params, is_definitions) {
                problems.push(Problem::error(
                    ProblemKind::ScriptedEffectBlock,
                    tf!(
                        "Invalid child block `{param} = {{ ... }}` inside scripted effect/trigger `{effect}` near line {line}",
                        param = &v.param,
                        effect = &v.effect,
                        line = v.line
                    ),
                ));
            }
            for v in script_check::find_scripted_param_case_mismatches(text, &params, is_definitions) {
                problems.push(Problem::error(
                    ProblemKind::CaseMismatch,
                    tf!(
                        "Parameter `{param}` in `{effect}` has wrong capitalisation (expected `{expected}`)",
                        param = &v.param,
                        effect = &v.effect,
                        expected = &v.expected
                    ),
                ));
            }
            check_duplicate_single_valued_keys(category, &entries, problems);
            check_duplicate_named_blocks(&entries, problems);
            if !sources.is_empty() {
                check_source_coverage(&entries, vanilla, &[], sources, modern, problems);
                check_case_mismatches(text, &entries, vanilla, &[], sources, problems);
                check_dangling_references(&entries, vanilla, sources, problems);
            }
            if let Some((ctx, known)) = script_ctx {
                check_unknown_script_names(ctx, known, category, text, vanilla, sources, problems);
            }
        }
        Err(e) => {
            problems.push(Problem::error(
                ProblemKind::Syntax,
                tf!("The merged script has a syntax error at {error}", error = e),
            ));
        }
    }
}

/// A localisation line without its `#` comment; a `#` inside quotes is text.
pub fn localisation_without_comment(line: &str) -> &str {
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '#' if !quoted => return &line[..i],
            _ => {}
        }
    }
    line
}

fn localisation_entry_problem(trimmed: &str, line_prefix: &str) -> Option<String> {
    let Some((key, rest)) = trimmed.split_once(':') else {
        return Some(format!("{line_prefix}missing `key:version \"text\"`"));
    };
    if key.is_empty() || key.contains([' ', '"']) {
        return Some(format!("{line_prefix}invalid localisation key `{key}`"));
    }
    let rest = rest.trim_start();
    let (version, quoted) = if rest.starts_with('"') {
        ("", rest)
    } else {
        match rest.split_once(char::is_whitespace) {
            Some((version, quoted)) => (version, quoted.trim_start()),
            None => ("", rest),
        }
    };
    if !version.is_empty() && !version.bytes().all(|b| b.is_ascii_digit()) {
        return Some(format!("{line_prefix}`{version}` is not a version number"));
    }
    if !quoted.starts_with('"') || !quoted.ends_with('"') || quoted.len() < 2 {
        return Some(format!("{line_prefix}text must be quoted"));
    }
    let inner = &quoted[1..quoted.len() - 1];
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => drop(chars.next()),
            '"' => {
                return Some(format!("{line_prefix}unescaped `\"` in text"));
            }
            _ => {}
        }
    }
    None
}

fn collect_color_codes(text: &str, out: &mut Vec<char>) {
    for raw in text.lines() {
        let code = localisation_without_comment(raw);
        let mut chars = code.chars();
        while let Some(c) = chars.next() {
            if c == '§'
                && let Some(next) = chars.next()
            {
                out.push(next);
            }
        }
    }
}

fn check_localisation_key_cases(text: &str, vanilla: Option<&Source>, sources: &[Source], problems: &mut Vec<Problem>) {
    let mut source_keys = HashSet::new();
    let mut source_keys_ci: HashMap<(String, String), String> = HashMap::new();
    for src in vanilla.into_iter().chain(sources) {
        for full_key in super::source::index("localisation", &src.text).into_keys() {
            if let Some((lang, key)) = full_key.split_once(':') {
                source_keys_ci
                    .entry((lang.to_owned(), key.to_ascii_lowercase()))
                    .or_insert_with(|| key.to_owned());
            }
            source_keys.insert(full_key);
        }
    }
    if source_keys.is_empty() {
        return;
    }
    let mut current = "";
    let mut reported: HashSet<(String, String)> = HashSet::new();
    for raw in text.lines() {
        let line = raw.trim_start_matches('\u{feff}');
        let code = localisation_without_comment(line).trim();
        if code.is_empty() {
            continue;
        }
        if !line.starts_with([' ', '\t']) && code.ends_with(':') {
            let header = code.trim_end_matches(':');
            current = if super::conflicts::is_language_header(header) { header } else { "" };
            continue;
        }
        if !current.is_empty()
            && let Some((k, _)) = code.split_once(':')
            && !k.is_empty()
            && !k.contains([' ', '"'])
            && !source_keys.contains(&format!("{current}:{k}"))
            && let Some(expected) = source_keys_ci.get(&(current.to_owned(), k.to_ascii_lowercase()))
            && reported.insert((current.to_owned(), k.to_owned()))
        {
            problems.push(Problem::error(
                ProblemKind::CaseMismatch,
                tf!(
                    "Localisation key `{got}` has wrong capitalisation (expected `{name}`)",
                    got = k,
                    name = expected
                ),
            ));
        }
    }
}

fn check_localisation_color_codes(text: &str, vanilla: Option<&Source>, previous: &[Source], sources: &[Source], problems: &mut Vec<Problem>) {
    let mut source_codes_vec = Vec::new();
    for src in vanilla.into_iter().chain(previous).chain(sources) {
        collect_color_codes(&src.text, &mut source_codes_vec);
    }
    if source_codes_vec.is_empty() {
        return;
    }
    let source_codes: HashSet<char> = source_codes_vec.iter().copied().collect();
    let mut found = Vec::new();
    collect_color_codes(text, &mut found);
    let mut reported: HashSet<char> = HashSet::new();
    for c in found {
        if c.is_ascii_alphabetic()
            && !source_codes.contains(&c)
            && let Some(&expected) = source_codes_vec.iter().find(|&&s| s.eq_ignore_ascii_case(&c))
            && reported.insert(c)
        {
            problems.push(Problem::error(
                ProblemKind::CaseMismatch,
                tf!(
                    "Localisation color code `§{got}` has wrong capitalisation (expected `§{expected}`)",
                    got = c,
                    expected = expected
                ),
            ));
        }
    }
}

/// Problems in a whole localisation file: language headers and
/// `key:version "text"` lines, with closed quotes.
pub fn localisation_problems(text: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut in_language = false;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim_start_matches('\u{feff}');
        let trimmed = localisation_without_comment(line).trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let number = index + 1;
        if !line.starts_with([' ', '\t']) && trimmed.ends_with(':') {
            let header = trimmed.trim_end_matches(':');
            if crate::merge::conflicts::is_language_header(header) {
                in_language = true;
            } else {
                problems.push(format!("Line {number}: `{header}` is not a language header"));
            }
            continue;
        }
        if !in_language {
            problems.push(format!("Line {number}: entry before any language header"));
            continue;
        }
        if let Some(problem) = localisation_entry_problem(trimmed, &format!("Line {number}: ")) {
            problems.push(problem);
        }
    }
    if !in_language && problems.is_empty() {
        problems.push("The localisation file has no `l_<language>:` header".into());
    }
    problems
}

/// Returns whether `key` is single-valued (must appear at most once per block)
/// in `category`. Block-valued keys count too: duplicate `potential`, `allow`
/// or `cost` blocks would otherwise silently drop one mod's change.
fn is_single_valued_key(category: &str, key: &str) -> bool {
    let lower_cat = category.to_ascii_lowercase();
    let lower_key = key.to_ascii_lowercase();
    let common = ["category", "icon", "picture", "show_sound", "potential", "allow", "trigger"];
    if common.contains(&lower_key.as_str()) {
        return true;
    }
    if lower_cat.contains("buildings") {
        return matches!(
            lower_key.as_str(),
            "base_buildtime"
                | "base_cap_amount"
                | "can_build"
                | "can_demolish"
                | "can_be_ruined"
                | "can_be_disabled"
                | "is_capped_by_modifier"
                | "exempt_from_ai_planet_specialization"
                | "position_priority"
                | "cost"
        );
    }
    if lower_cat.contains("pop_jobs") {
        return matches!(
            lower_key.as_str(),
            "condition_string"
                | "building_icon"
                | "clothes_texture_index"
                | "exempt_from_ai_economy_specialization"
                | "is_capped_by_modifier"
                | "count_as_available_for_ai"
        );
    }
    if lower_cat.contains("technology") {
        return matches!(
            lower_key.as_str(),
            "area" | "tier" | "cost" | "is_rare" | "is_dangerous" | "is_reverse_engineerable" | "start_tech"
        );
    }
    if lower_cat == "events" {
        return matches!(
            lower_key.as_str(),
            "id" | "title" | "is_triggered_only" | "hide_window" | "fire_only_once" | "mean_time_to_happen"
        );
    }
    false
}

fn guard_of(value: &Value) -> Option<&Value> {
    let Value::Block(inner) = value else {
        return None;
    };
    inner.iter().find_map(|entry| match entry {
        Entry::Assign {
            key,
            value: guard @ Value::Block(_),
            ..
        } if ["trigger", "limit", "potential"].iter().any(|g| key.eq_ignore_ascii_case(g)) => Some(guard),
        _ => None,
    })
}

fn check_duplicate_single_valued_keys(category: &str, entries: &[Entry], problems: &mut Vec<Problem>) {
    // A repeat only conflicts when it sets different values outright: a copy
    // equal to an earlier one is harmless, and a block guarded by a
    // `trigger`/`limit`/`potential` is a variant the game picks by condition,
    // so it conflicts only with an earlier copy under the same guard.
    let mut seen: HashMap<String, Vec<&Value>> = HashMap::new();
    let mut guarded: HashMap<String, Vec<(&Value, &Value)>> = HashMap::new();
    let mut reported: HashSet<String> = HashSet::new();
    for entry in entries {
        match entry {
            Entry::Assign { key, value, .. } => {
                if is_single_valued_key(category, key) {
                    let lower = key.to_ascii_lowercase();
                    let conflict = if let Some(guard) = guard_of(value) {
                        let variants = guarded.entry(lower.clone()).or_default();
                        match variants.iter().find(|(g, _)| *g == guard) {
                            Some((_, body)) => *body != value,
                            None => {
                                variants.push((guard, value));
                                false
                            }
                        }
                    } else {
                        let distinct = seen.entry(lower.clone()).or_default();
                        if distinct.contains(&value) {
                            false
                        } else {
                            distinct.push(value);
                            distinct.len() == 2
                        }
                    };
                    if conflict && reported.insert(lower) {
                        problems.push(Problem::error(
                            ProblemKind::DuplicateScalarKey,
                            tf!("Single-valued key `{key}` appears more than once in the same block", key = key),
                        ));
                    }
                }
                if let Value::Block(inner) = value {
                    check_duplicate_single_valued_keys(category, inner, problems);
                }
            }
            Entry::Item(Value::Block(inner)) => check_duplicate_single_valued_keys(category, inner, problems),
            Entry::Item(Value::Scalar(_)) => {}
        }
    }
}

fn name_of(value: &Value) -> Option<&str> {
    let Value::Block(inner) = value else {
        return None;
    };
    inner.iter().find_map(|entry| match entry {
        Entry::Assign {
            key,
            value: Value::Scalar(name),
            ..
        } if key.eq_ignore_ascii_case("name") => Some(name.as_str()),
        _ => None,
    })
}

fn named_block_guard(value: &Value) -> Option<&Value> {
    let Value::Block(inner) = value else {
        return None;
    };
    inner.iter().find_map(|entry| match entry {
        Entry::Assign {
            key,
            value: guard @ Value::Block(_),
            ..
        } if ["limit", "potential", "allow"].iter().any(|g| key.eq_ignore_ascii_case(g)) || key.to_ascii_lowercase().ends_with("trigger") => Some(guard),
        _ => None,
    })
}

/// Sibling `option` blocks that share a `name` are a merge that duplicated an
/// entry instead of combining it (the game lists both, e.g. a policy option
/// twice). Variants under different guards are the game's own choice and stay
/// allowed. Other keys are not checked: effect blocks like `create_fleet`
/// reuse `name` freely.
fn check_duplicate_named_blocks(entries: &[Entry], problems: &mut Vec<Problem>) {
    let mut seen: HashMap<&str, Vec<Option<&Value>>> = HashMap::new();
    let mut reported: HashSet<&str> = HashSet::new();
    for entry in entries {
        match entry {
            Entry::Assign { key, value, .. } => {
                let name = if key.eq_ignore_ascii_case("option") { name_of(value) } else { None };
                if let Some(name) = name {
                    let guards = seen.entry(name).or_default();
                    let guard = named_block_guard(value);
                    if guards.contains(&guard) && reported.insert(name) {
                        problems.push(Problem::error(
                            ProblemKind::DuplicateNamedBlock,
                            tf!("Two `{key}` blocks are both named {name}", key = key, name = name),
                        ));
                    }
                    guards.push(guard);
                }
                if let Value::Block(inner) = value {
                    check_duplicate_named_blocks(inner, problems);
                }
            }
            Entry::Item(Value::Block(inner)) => check_duplicate_named_blocks(inner, problems),
            Entry::Item(Value::Scalar(_)) => {}
        }
    }
}

/// Flattens an entry tree into path-qualified normalized leaf signatures
/// (`parent/key=value`, `parent/key={}`) for coverage checking. Transparently
/// flattens `AND` / `OR` wrappers so legitimate trigger restructuring doesn't
/// trigger false positives.
pub fn leaf_signatures(entries: &[Entry], out: &mut Vec<String>) {
    leaves_at("", entries, out);
}

fn join_path(prefix: &str, key: &str) -> String {
    if prefix.is_empty() { key.to_owned() } else { format!("{prefix}/{key}") }
}

fn normalized_scalar(value: &str) -> String {
    value.trim().trim_matches('"').to_owned()
}

fn leaves_at(prefix: &str, entries: &[Entry], out: &mut Vec<String>) {
    for entry in entries {
        match entry {
            Entry::Assign { key, value, .. } => {
                let raw = key.trim_end_matches('?');
                match value {
                    Value::Scalar(v) => {
                        let path = join_path(prefix, raw);
                        out.push(format!("{path}={}", normalized_scalar(v)));
                    }
                    Value::Block(inner) => {
                        let lower = raw.to_ascii_lowercase();
                        if matches!(lower.as_str(), "and" | "or") {
                            leaves_at(prefix, inner, out);
                        } else {
                            let segment = if matches!(lower.as_str(), "not" | "nor" | "nand") {
                                lower.as_str()
                            } else {
                                raw
                            };
                            let path = join_path(prefix, segment);
                            out.push(format!("{path}={{}}"));
                            leaves_at(&path, inner, out);
                        }
                    }
                }
            }
            Entry::Item(Value::Scalar(s)) => out.push(if prefix.is_empty() {
                normalized_scalar(s)
            } else {
                format!("{prefix}={}", normalized_scalar(s))
            }),
            Entry::Item(Value::Block(inner)) => leaves_at(prefix, inner, out),
        }
    }
}

/// The scalar values each path has in `leaves`.
fn values_by_path(leaves: &[String], out: &mut HashMap<String, HashSet<String>>) {
    for leaf in leaves {
        if let Some((path, value)) = leaf.split_once('=')
            && value != "{}"
        {
            out.entry(path.to_owned()).or_default().insert(value.to_owned());
        }
    }
}

/// Signatures of `text` with old-style `exists = scope` checks folded into
/// optional scopes, so a candidate written as `scope? = { .. }` covers a
/// source that used the older pair. Only done when the game has optional
/// scopes; before that the `exists` guard is a real part of the source.
fn leaves_of(text: &str, modern: bool) -> Option<Vec<String>> {
    let text = if modern { super::modernize::modernize(text).0 } else { text.to_owned() };
    let entries = script::parse(&text).ok()?;
    let mut leaves = Vec::new();
    leaf_signatures(&entries, &mut leaves);
    Some(leaves)
}

/// Collapses the two ways Stellaris spells the same ethic condition.
/// `has_ethic = ethic_pacifist` together with
/// `has_ethic = ethic_fanatic_pacifist` means the same as
/// `is_pacifist = yes`; the xenophile and xenophobe pairs work the same
/// way, and a fanatic ethic alone matches its `is_fanatic_*` trigger.
/// Without this, a merge that rewrites one form as the other looks like it
/// dropped an addition.
fn normalize_ethics(leaves: &mut Vec<String>) {
    let mut ethics: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    leaves.retain(|leaf| {
        let Some((path, value)) = leaf.split_once('=') else { return true };
        let Some(parent) = path.strip_suffix("/has_ethic") else { return true };
        ethics.entry(parent.to_owned()).or_default().insert(value.to_owned());
        false
    });
    for (parent, values) in ethics {
        let mut rest = values;
        let mut normalized = Vec::new();
        for base in [
            "materialist",
            "spiritualist",
            "militarist",
            "pacifist",
            "xenophile",
            "xenophobe",
            "authoritarian",
            "egalitarian",
        ] {
            let ethic = format!("ethic_{base}");
            let fanatic = format!("ethic_fanatic_{base}");
            if rest.contains(&ethic) && rest.contains(&fanatic) {
                rest.remove(&ethic);
                rest.remove(&fanatic);
                normalized.push(format!("{parent}/is_{base}=yes"));
            } else if rest.remove(&fanatic) {
                normalized.push(format!("{parent}/is_fanatic_{base}=yes"));
            }
        }
        for value in rest {
            normalized.push(format!("{parent}/has_ethic={value}"));
        }
        leaves.extend(normalized);
    }
}

/// Rewrites the boolean leaves of `NOR = { is_x = yes }` and
/// `NOT = { is_x = yes }` as `is_x = no` at the parent path. Merges often
/// rewrite the block form as the flat one, which is equivalent.
fn normalize_negations(leaves: &mut Vec<String>) {
    // The block marker itself isn't a change; its leaves carry the meaning.
    leaves.retain(|leaf| {
        !matches!(
            leaf.rsplit_once('='),
            Some((path, "{}")) if path == "nor" || path == "not" || path.ends_with("/nor") || path.ends_with("/not")
        )
    });
    for leaf in leaves {
        let Some((path, value)) = leaf.split_once('=') else { continue };
        if value != "yes" && value != "no" {
            continue;
        }
        let Some((block, key)) = path.rsplit_once('/') else { continue };
        if !block.ends_with("/nor") && !block.ends_with("/not") {
            continue;
        }
        if !key.starts_with("is_") {
            continue;
        }
        let Some((parent, _)) = block.rsplit_once('/') else { continue };
        let flipped = if value == "yes" { "no" } else { "yes" };
        *leaf = format!("{parent}/{key}={flipped}");
    }
}

/// Checks that additions each source made relative to `vanilla` survive in `result`.
fn check_source_coverage(
    result_entries: &[Entry],
    vanilla: Option<&Source>,
    previous: &[Source],
    sources: &[Source],
    modern: Option<bool>,
    problems: &mut Vec<Problem>,
) {
    let base = vanilla.map(|v| v.text.as_str());
    let modern = modern.unwrap_or_else(|| super::modernize::enabled(None, base.as_slice()));
    let mut result_leaves = Vec::new();
    leaf_signatures(result_entries, &mut result_leaves);
    normalize_ethics(&mut result_leaves);
    normalize_negations(&mut result_leaves);
    let result_set: HashSet<String> = result_leaves.iter().cloned().collect();
    let mut result_values: HashMap<String, HashSet<String>> = HashMap::new();
    values_by_path(&result_leaves, &mut result_values);

    let mut vanilla_leaves = vanilla.and_then(|v| leaves_of(&v.text, modern)).unwrap_or_default();
    normalize_ethics(&mut vanilla_leaves);
    normalize_negations(&mut vanilla_leaves);
    let vanilla_set: HashSet<String> = vanilla_leaves.iter().cloned().collect();
    let mut vanilla_values: HashMap<String, HashSet<String>> = HashMap::new();
    values_by_path(&vanilla_leaves, &mut vanilla_values);

    let mut previous_leaves: Vec<String> = previous.iter().flat_map(|p| leaves_of(&p.text, modern).unwrap_or_default()).collect();
    normalize_ethics(&mut previous_leaves);
    normalize_negations(&mut previous_leaves);
    let previous_set: HashSet<String> = previous_leaves.into_iter().collect();

    // Values each source *changed* at a path. A source that keeps the base
    // game's value doesn't take part in a priority decision.
    let mut changed_values: HashMap<String, HashSet<String>> = HashMap::new();
    let mut by_source: Vec<Vec<String>> = Vec::new();
    for s in sources {
        let mut leaves = leaves_of(&s.text, modern).unwrap_or_default();
        normalize_ethics(&mut leaves);
        normalize_negations(&mut leaves);
        for leaf in &leaves {
            if vanilla_set.contains(leaf) || previous_set.contains(leaf) {
                continue;
            }
            if let Some((path, value)) = leaf.split_once('=')
                && value != "{}"
            {
                let unchanged = vanilla_values.get(path).is_some_and(|values| values.contains(value));
                if !unchanged {
                    changed_values.entry(path.to_owned()).or_default().insert(value.to_owned());
                }
            }
        }
        by_source.push(leaves);
    }

    for (s, leaves) in sources.iter().zip(by_source) {
        let mut dropped = Vec::new();
        let mut seen = HashSet::new();
        for leaf in leaves {
            if !seen.insert(leaf.clone()) || vanilla_set.contains(&leaf) || previous_set.contains(&leaf) || result_set.contains(&leaf) {
                continue;
            }
            if let Some((path, value)) = leaf.split_once('=')
                && value != "{}"
            {
                // A game update sometimes renames a script value. Keeping
                // the current game's `value:...` reference instead of an
                // older mod's one is a priority choice, not a lost change.
                let script_value_pick = value.starts_with("value:") && result_values.get(path).is_some_and(|kept| kept.iter().any(|v| v.starts_with("value:")));
                if script_value_pick {
                    continue;
                }
                // Several sources changed this path differently and the
                // result kept one of those values: priority chose it, so the
                // losing sources aren't missing anything.
                let priority_pick = changed_values
                    .get(path)
                    .is_some_and(|changed| changed.len() > 1 && result_values.get(path).is_some_and(|kept| kept.iter().any(|v| changed.contains(v))));
                if priority_pick {
                    continue;
                }
            }
            dropped.push(leaf);
        }
        if !dropped.is_empty() {
            let sample: Vec<&str> = dropped.iter().take(4).map(String::as_str).collect();
            let more = if dropped.len() > 4 {
                format!(" (+{} more)", dropped.len() - 4)
            } else {
                String::new()
            };
            problems.push(Problem {
                severity: Severity::Error,
                kind: ProblemKind::DroppedAddition,
                message: tf!(
                    "Missing additions from {name}: {items}{more}",
                    name = &s.label,
                    items = sample.join(", "),
                    more = more
                ),
                source_label: Some(s.label.clone()),
            });
        }
    }
}

fn check_unknown_script_names(
    ctx: &ScriptContext,
    known: &Known,
    category: &str,
    text: &str,
    vanilla: Option<&Source>,
    sources: &[Source],
    problems: &mut Vec<Problem>,
) {
    let rel_path = format!("{category}/merged.txt");
    let mut allowed: HashSet<String> = HashSet::new();
    for s in sources.iter().chain(vanilla) {
        for (_, name, _, _) in script_check::check_text(ctx, known, &rel_path, &s.text) {
            allowed.insert(name);
        }
    }
    let found = script_check::check_text(ctx, known, &rel_path, text);
    let mut flagged = Vec::new();
    for (_, name, _, problem) in found {
        if matches!(
            problem,
            script_check::Problem::Unknown | script_check::Problem::WrongKind | script_check::Problem::Capitalisation
        ) && !allowed.contains(&name)
            && !flagged.contains(&name)
        {
            flagged.push(name);
        }
    }
    if !flagged.is_empty() {
        problems.push(Problem::warning(
            ProblemKind::UnknownScriptName,
            tf!("Unknown or misplaced script names introduced: {names}", names = flagged.join(", ")),
        ));
    }
}

fn strip_script_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        out.push_str(localisation_without_comment(line));
    }
    out
}

fn collect_case_reference(
    entries: &[Entry],
    keys: &mut HashSet<String>,
    keys_ci: &mut HashMap<String, String>,
    values: &mut HashSet<String>,
    values_ci: &mut HashMap<String, String>,
) {
    for entry in entries {
        match entry {
            Entry::Assign { key, value, .. } => {
                let k = key.trim_end_matches('?');
                let is_logic_block = matches!(value, Value::Block(_)) && matches!(k.to_ascii_lowercase().as_str(), "and" | "or" | "not" | "nor" | "nand");
                if !is_logic_block && !k.is_empty() {
                    keys.insert(k.to_owned());
                    keys_ci.entry(k.to_ascii_lowercase()).or_insert_with(|| k.to_owned());
                }
                match value {
                    Value::Scalar(v) => {
                        let clean = v.trim().trim_matches('"');
                        if !clean.is_empty() {
                            values.insert(clean.to_owned());
                            values_ci.entry(clean.to_ascii_lowercase()).or_insert_with(|| clean.to_owned());
                        }
                    }
                    Value::Block(inner) => collect_case_reference(inner, keys, keys_ci, values, values_ci),
                }
            }
            Entry::Item(Value::Scalar(v)) => {
                let clean = v.trim().trim_matches('"');
                if !clean.is_empty() {
                    values.insert(clean.to_owned());
                    values_ci.entry(clean.to_ascii_lowercase()).or_insert_with(|| clean.to_owned());
                }
            }
            Entry::Item(Value::Block(inner)) => collect_case_reference(inner, keys, keys_ci, values, values_ci),
        }
    }
}

struct CaseRefs<'a> {
    keys: &'a HashSet<String>,
    keys_ci: &'a HashMap<String, String>,
    values: &'a HashSet<String>,
    values_ci: &'a HashMap<String, String>,
}

fn check_entries_case_mismatches(
    entries: &[Entry],
    refs: &CaseRefs<'_>,
    in_inline_script: bool,
    reported: &mut HashSet<(&'static str, String)>,
    problems: &mut Vec<Problem>,
) {
    let check_value = |v: &str, in_inline: bool, reported: &mut HashSet<(&'static str, String)>, problems: &mut Vec<Problem>| {
        let clean = v.trim().trim_matches('"');
        if clean.is_empty() {
            return;
        }
        if !in_inline && (clean.eq_ignore_ascii_case("yes") || clean.eq_ignore_ascii_case("no")) {
            return;
        }
        if !refs.values.contains(clean)
            && let Some(expected) = refs.values_ci.get(&clean.to_ascii_lowercase())
            && reported.insert(("value", clean.to_owned()))
        {
            problems.push(Problem::error(
                ProblemKind::CaseMismatch,
                tf!(
                    "Identifier `{got}` has wrong capitalisation (expected `{expected}`)",
                    got = clean,
                    expected = expected
                ),
            ));
        }
    };
    for entry in entries {
        match entry {
            Entry::Assign { key, value, .. } => {
                let k = key.trim_end_matches('?');
                let is_logic_block = matches!(value, Value::Block(_)) && matches!(k.to_ascii_lowercase().as_str(), "and" | "or" | "not" | "nor" | "nand");
                if !is_logic_block
                    && !k.is_empty()
                    && !refs.keys.contains(k)
                    && let Some(expected) = refs.keys_ci.get(&k.to_ascii_lowercase())
                    && reported.insert(("key", k.to_owned()))
                {
                    problems.push(Problem::error(
                        ProblemKind::CaseMismatch,
                        tf!("Key `{got}` has wrong capitalisation (expected `{expected}`)", got = k, expected = expected),
                    ));
                }
                match value {
                    Value::Scalar(v) => check_value(v, in_inline_script, reported, problems),
                    Value::Block(inner) => {
                        let nested_inline = in_inline_script || k.eq_ignore_ascii_case("inline_script");
                        check_entries_case_mismatches(inner, refs, nested_inline, reported, problems);
                    }
                }
            }
            Entry::Item(Value::Scalar(v)) => check_value(v, in_inline_script, reported, problems),
            Entry::Item(Value::Block(inner)) => check_entries_case_mismatches(inner, refs, in_inline_script, reported, problems),
        }
    }
}

/// Checks that merged script keys, identifiers, paths, and macro placeholders
/// do not introduce a different letter case for any name present in the source
/// scripts (`vanilla`, `previous`, and `sources`).
fn check_case_mismatches(text: &str, entries: &[Entry], vanilla: Option<&Source>, previous: &[Source], sources: &[Source], problems: &mut Vec<Problem>) {
    let mut source_macros = HashSet::new();
    let mut source_macros_ci: HashMap<String, String> = HashMap::new();
    let mut source_keys = HashSet::new();
    let mut source_keys_ci: HashMap<String, String> = HashMap::new();
    let mut source_values = HashSet::new();
    let mut source_values_ci: HashMap<String, String> = HashMap::new();

    for src in vanilla.into_iter().chain(previous).chain(sources) {
        let mut macros = HashSet::new();
        script_check::extract_dollar_params(&strip_script_comments(&src.text), &mut macros);
        for m in macros {
            source_macros_ci.entry(m.to_ascii_lowercase()).or_insert_with(|| m.clone());
            source_macros.insert(m);
        }
        if let Ok(parsed) = script::parse(&src.text) {
            collect_case_reference(&parsed, &mut source_keys, &mut source_keys_ci, &mut source_values, &mut source_values_ci);
        }
    }

    let mut reported: HashSet<(&'static str, String)> = HashSet::new();
    let mut result_macros = HashSet::new();
    script_check::extract_dollar_params(&strip_script_comments(text), &mut result_macros);
    let mut result_macros_sorted: Vec<String> = result_macros.into_iter().collect();
    result_macros_sorted.sort();
    for p in result_macros_sorted {
        if !source_macros.contains(&p)
            && let Some(expected) = source_macros_ci.get(&p.to_ascii_lowercase())
            && reported.insert(("macro", p.clone()))
        {
            problems.push(Problem::error(
                ProblemKind::CaseMismatch,
                tf!(
                    "Macro parameter `{got}` has wrong capitalisation (expected `{expected}`)",
                    got = p,
                    expected = expected
                ),
            ));
        }
    }

    let refs = CaseRefs {
        keys: &source_keys,
        keys_ci: &source_keys_ci,
        values: &source_values,
        values_ci: &source_values_ci,
    };
    check_entries_case_mismatches(entries, &refs, false, &mut reported, problems);
}

/// Whether two Paradox scripts are byte-identical (trimmed) or AST-identical
/// (ignoring whitespace and comments).
pub fn scripts_equivalent(a: &str, b: &str) -> bool {
    if a.trim() == b.trim() {
        return true;
    }
    match (script::parse(a), script::parse(b)) {
        (Ok(ea), Ok(eb)) => ea == eb,
        _ => false,
    }
}

/// Returns the winning source index in `sources` (in load order) according to
/// the folder's LIOS/FIOS, VFS path-shadowing, and ASCII file-stem precedence rules.
pub fn winner_index(category: &str, sources: &[Source]) -> Option<usize> {
    if sources.is_empty() {
        return None;
    }
    let fios = super::conflicts::is_fios(category);
    let mut candidates: Vec<usize> = (0..sources.len()).collect();
    if category == "localisation" {
        let in_replace = |file: &str| file.split('/').rev().skip(1).any(|part| super::conflicts::vfs_paths_equal(part, "replace"));
        let replacing: Vec<usize> = candidates.iter().copied().filter(|&i| in_replace(&sources[i].file)).collect();
        if !replacing.is_empty() && replacing.len() < candidates.len() {
            candidates = replacing;
        }
    }
    // VFS shadowing: an identical relative path in a later source replaces earlier
    // copies before Stellaris scans the directory (even in FIOS folders).
    let mut latest_for_path: HashMap<String, usize> = HashMap::new();
    for &i in &candidates {
        let file = &sources[i].file;
        if !file.is_empty() {
            latest_for_path.insert(super::conflicts::vfs_path_key(file), i);
        }
    }
    let surviving: Vec<usize> = candidates
        .into_iter()
        .filter(|&i| {
            let file = &sources[i].file;
            file.is_empty() || latest_for_path.get(&super::conflicts::vfs_path_key(file)).copied() == Some(i)
        })
        .collect();
    if fios {
        surviving
            .into_iter()
            .min_by(|&a, &b| (super::conflicts::file_stem(&sources[a].file), a).cmp(&(super::conflicts::file_stem(&sources[b].file), b)))
    } else {
        surviving
            .into_iter()
            .max_by(|&a, &b| (super::conflicts::file_stem(&sources[a].file), a).cmp(&(super::conflicts::file_stem(&sources[b].file), b)))
    }
}

/// If `merged` is byte- or AST-identical to the natural winning source in
/// `sources` (so emitting it to the patch adds zero behavior over what already
/// wins in load order), returns that winning source's label.
pub fn redundant_winner_label<'a>(category: &str, merged: &str, sources: &'a [Source]) -> Option<&'a str> {
    if sources.len() < 2 {
        return None;
    }
    let idx = winner_index(category, sources)?;
    scripts_equivalent(merged, &sources[idx].text).then_some(sources[idx].label.as_str())
}

/// If `merged` is byte- or AST-identical to the last source file in `sources`
/// (which already wins in load order), returns that source's label.
pub fn redundant_file_winner_label<'a>(merged: &str, sources: &'a [Source]) -> Option<&'a str> {
    if sources.len() < 2 {
        return None;
    }
    let last = sources.last()?;
    scripts_equivalent(merged, &last.text).then_some(last.label.as_str())
}

fn is_empty_object_stub(text: &str) -> bool {
    let Ok(entries) = script::parse(text) else {
        return false;
    };
    matches!(
        entries.as_slice(),
        [Entry::Assign { value: Value::Block(inner), .. }] if inner.is_empty()
    )
}

/// Warns when `sources` plus an emitted patch (`patch_file`) would produce 3 or
/// more definitions of `key` across the load order, listing each provider file
/// and suggesting stub-suppression or an explicit `overwrite` marker.
pub fn check_many_definitions(key: &str, sources: &[Source], patch_file: Option<&str>) -> Option<Problem> {
    let total = sources.len() + usize::from(patch_file.is_some());
    if total < 3 {
        return None;
    }
    let mut providers: Vec<String> = sources
        .iter()
        .map(|s| {
            if is_empty_object_stub(&s.text) {
                format!("{} ({} [stub])", s.label, s.file)
            } else {
                format!("{} ({})", s.label, s.file)
            }
        })
        .collect();
    if let Some(file) = patch_file {
        providers.push(format!("Patch ({file})"));
    }
    let has_stub = sources.iter().any(|s| is_empty_object_stub(&s.text));
    let suggestion = if has_stub {
        t!("Consider suppressing the empty stub or adding an explicit overwrite marker.")
    } else {
        t!("Consider suppressing redundant definitions or adding an explicit overwrite marker.")
    };
    Some(Problem::warning(
        ProblemKind::ManyDefinitions,
        tf!(
            "{count} definitions of `{key}` across load order ({providers}). {suggestion}",
            count = total,
            key = key,
            providers = providers.join(", "),
            suggestion = suggestion.as_str()
        ),
    ))
}

fn is_ref_domain_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("covenant") || k.contains("patron") || k.contains("event_chain")
}

fn is_plain_identifier(raw: &str) -> bool {
    let s = raw.trim().trim_matches('"');
    if s.is_empty() || matches!(s, "yes" | "no" | "prev" | "this" | "root" | "from") {
        return false;
    }
    if s.starts_with('@') || s.contains([':', '.']) {
        return false;
    }
    let numeric = s.trim_start_matches('-').starts_with(|d: char| d.is_ascii_digit() || d == '.');
    !numeric
}

fn collect_source_tokens(entries: &[Entry], out: &mut HashSet<String>) {
    for entry in entries {
        match entry {
            Entry::Assign { key, value, .. } => {
                out.insert(key.clone());
                match value {
                    Value::Scalar(s) => {
                        let clean = s.trim().trim_matches('"');
                        if !clean.is_empty() {
                            out.insert(clean.to_owned());
                        }
                    }
                    Value::Block(inner) => collect_source_tokens(inner, out),
                }
            }
            Entry::Item(Value::Scalar(s)) => {
                let clean = s.trim().trim_matches('"');
                if !clean.is_empty() {
                    out.insert(clean.to_owned());
                }
            }
            Entry::Item(Value::Block(inner)) => collect_source_tokens(inner, out),
        }
    }
}

fn collect_domain_refs(entries: &[Entry], in_domain_block: bool, out: &mut Vec<String>) {
    for entry in entries {
        match entry {
            Entry::Assign { key, value, .. } => {
                let domain_key = is_ref_domain_key(key);
                if domain_key && !out.contains(key) {
                    out.push(key.clone());
                }
                match value {
                    Value::Scalar(s) => {
                        if (domain_key || in_domain_block) && is_plain_identifier(s) {
                            let clean = s.trim().trim_matches('"').to_owned();
                            if !out.contains(&clean) {
                                out.push(clean);
                            }
                        }
                    }
                    Value::Block(inner) => collect_domain_refs(inner, domain_key || in_domain_block, out),
                }
            }
            Entry::Item(Value::Scalar(s)) => {
                if in_domain_block && is_plain_identifier(s) {
                    let clean = s.trim().trim_matches('"').to_owned();
                    if !out.contains(&clean) {
                        out.push(clean);
                    }
                }
            }
            Entry::Item(Value::Block(inner)) => collect_domain_refs(inner, in_domain_block, out),
        }
    }
}

/// Validates that every covenant, patron, and event-chain key or identifier
/// referenced in `entries` exists in the merged source set (`vanilla` +
/// `sources`), failing loudly on dangling references.
fn check_dangling_references(entries: &[Entry], vanilla: Option<&Source>, sources: &[Source], problems: &mut Vec<Problem>) {
    let mut known: HashSet<String> = HashSet::new();
    for src in sources.iter().chain(vanilla) {
        if let Ok(parsed) = script::parse(&src.text) {
            collect_source_tokens(&parsed, &mut known);
        }
    }
    let mut refs = Vec::new();
    collect_domain_refs(entries, false, &mut refs);
    let missing: Vec<String> = refs.into_iter().filter(|r| !known.contains(r)).collect();
    if !missing.is_empty() {
        problems.push(Problem::error(
            ProblemKind::DanglingReference,
            tf!(
                "Dangling covenant/patron/event-chain reference(s) not in the merged source set: {names}",
                names = missing.join(", ")
            ),
        ));
    }
}

/// Checks `text` for dangling covenant, patron, or event-chain references
/// against `vanilla` and `sources`, returning an error message if any are
/// missing from the merged source set.
pub fn check_dangling_references_text(text: &str, vanilla: Option<&Source>, sources: &[Source]) -> Result<(), String> {
    if sources.is_empty() {
        return Ok(());
    }
    let Ok(entries) = script::parse(text) else {
        return Ok(());
    };
    let mut problems = Vec::new();
    check_dangling_references(&entries, vanilla, sources, &mut problems);
    match problems.first() {
        Some(p) => Err(p.message.clone()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(label: &str, text: &str) -> Source {
        Source {
            label: label.into(),
            file: "common/buildings/t.txt".into(),
            text: text.into(),
        }
    }

    #[test]
    fn reports_dropped_source_additions() {
        let v = src("Vanilla", "building_lab = { cost = { minerals = 100 } }");
        let a = src(
            "Mod A",
            "building_lab = { cost = { minerals = 50 } planet_modifier = { job_researcher_add = 1 } }",
        );
        let b = src("Mod B", "building_lab = { cost = { minerals = 100 } triggered_desc = { text = extra } }");
        let bad = "building_lab = { cost = { minerals = 50 } planet_modifier = { job_researcher_add = 1 } }";
        let res = validate_object("common/buildings", "building_lab", bad, Some(&v), &[a.clone(), b.clone()], None);
        assert!(!res.is_ok());
        assert!(
            res.problems
                .iter()
                .any(|p| p.kind == ProblemKind::DroppedAddition && p.source_label.as_deref() == Some("Mod B"))
        );

        let good = "building_lab = { cost = { minerals = 50 } planet_modifier = { job_researcher_add = 1 } triggered_desc = { text = extra } }";
        let ok = validate_object("common/buildings", "building_lab", good, Some(&v), &[a, b], None);
        assert!(ok.is_ok(), "{:?}", ok.problems);
    }

    #[test]
    fn optional_scope_covers_the_old_exists_pair_but_not_a_dropped_leaf() {
        let vanilla = src("Vanilla", "building_lab = {\n\tpotential = {\n\t\towner? = { is_ai = no }\n\t}\n}");
        let old = "building_lab = {\n\tpotential = {\n\t\towner? = { is_ai = no }\n\t\texists = planet\n\t\tplanet = { has_x = yes has_y = yes }\n\t}\n}";
        let a = src("Mod A", old);
        let modern = "building_lab = {\n\tpotential = {\n\t\towner? = { is_ai = no }\n\t\tplanet? = { has_x = yes has_y = yes }\n\t}\n}";
        let ok = validate_object("common/buildings", "building_lab", modern, Some(&vanilla), std::slice::from_ref(&a), None);
        assert!(ok.is_ok(), "{:?}", ok.problems);

        let dropped = "building_lab = {\n\tpotential = {\n\t\towner? = { is_ai = no }\n\t\tplanet? = { has_x = yes }\n\t}\n}";
        let bad = validate_object("common/buildings", "building_lab", dropped, Some(&vanilla), &[a], None);
        assert!(
            bad.problems
                .iter()
                .any(|p| p.kind == ProblemKind::DroppedAddition && p.message.contains("has_y")),
            "{:?}",
            bad.problems
        );
    }

    #[test]
    fn without_optional_scopes_the_exists_guard_must_survive() {
        let vanilla = src("Vanilla", "building_lab = {\n\tpotential = {\n\t\tis_ai = no\n\t}\n}");
        let a = src(
            "Mod A",
            "building_lab = {\n\tpotential = {\n\t\tis_ai = no\n\t\texists = planet\n\t\tplanet = { has_x = yes }\n\t}\n}",
        );
        let modern = "building_lab = {\n\tpotential = {\n\t\tis_ai = no\n\t\tplanet? = { has_x = yes }\n\t}\n}";
        let res = validate_object("common/buildings", "building_lab", modern, Some(&vanilla), &[a], None);
        assert!(
            res.problems
                .iter()
                .any(|p| p.kind == ProblemKind::DroppedAddition && p.message.contains("exists=planet")),
            "{:?}",
            res.problems
        );
    }

    #[test]
    fn reports_duplicate_scalar_keys() {
        let dup = "building_lab = { category = research category = unity }";
        let res = validate_object("common/buildings", "building_lab", dup, None, &[], None);
        assert!(!res.is_ok());
        assert!(res.problems.iter().any(|p| p.kind == ProblemKind::DuplicateScalarKey));

        // Events can have multiple `desc = { trigger = ... }` blocks, which are not scalar.
        let event_ok = "country_event = { id = ns.1 desc = { text = a } desc = { text = b } }";
        assert!(validate_object("events", "ns.1", event_ok, None, &[], None).is_ok());
    }

    #[test]
    fn reports_duplicate_single_valued_blocks() {
        for (category, key, bad) in [
            (
                "common/buildings",
                "building_lab",
                "building_lab = { potential = { exists = owner } potential = { is_ai = no } }",
            ),
            (
                "common/buildings",
                "building_lab",
                "building_lab = { cost = { minerals = 1 } cost = { energy = 1 } }",
            ),
            ("events", "ns.1", "country_event = { id = ns.1 trigger = { a = yes } trigger = { b = yes } }"),
        ] {
            let res = validate_object(category, key, bad, None, &[], None);
            assert!(
                res.problems.iter().any(|p| p.kind == ProblemKind::DuplicateScalarKey),
                "{bad}: {:?}",
                res.problems
            );
        }
    }

    #[test]
    fn reports_two_policy_options_with_the_same_name() {
        let bad = "economic_policy = { option = { name = balanced ai_weight = { weight = 1 } } \
                   option = { name = balanced AI_weight = { factor = 5 } } }";
        let res = validate_object("common/policies", "economic_policy", bad, None, &[], None);
        assert!(res.problems.iter().any(|p| p.kind == ProblemKind::DuplicateNamedBlock), "{:?}", res.problems);
    }

    #[test]
    fn allows_event_options_sharing_a_name_under_different_triggers() {
        let ok = "country_event = { id = ns.1 \
                  option = { name = ns.1.a trigger = { has_x = yes } } \
                  option = { name = ns.1.a trigger = { has_y = yes } } }";
        let res = validate_object("events", "ns.1", ok, None, &[], None);
        assert!(res.is_ok(), "{:?}", res.problems);
    }

    #[test]
    fn reports_a_dropped_value_change() {
        let v = src("Vanilla", "building_lab = { cost = { minerals = 100 } }");
        let a = src("Mod A", "building_lab = { cost = { minerals = 50 } }");
        let kept_vanilla = "building_lab = { cost = { minerals = 100 } }";
        let res = validate_object("common/buildings", "building_lab", kept_vanilla, Some(&v), std::slice::from_ref(&a), None);
        assert!(res.problems.iter().any(|p| p.kind == ProblemKind::DroppedAddition), "{:?}", res.problems);

        // When both changed it differently, keeping either is a priority call.
        let b = src("Mod B", "building_lab = { cost = { minerals = 70 } }");
        let kept_a = "building_lab = { cost = { minerals = 50 } }";
        let ok = validate_object("common/buildings", "building_lab", kept_a, Some(&v), &[a, b], None);
        assert!(ok.is_ok(), "{:?}", ok.problems);
    }

    #[test]
    fn validates_scripted_variable_objects() {
        let ok = validate_object("common/scripted_variables", "@my_cost", "@helper = 1\n@my_cost = 100", None, &[], None);
        assert!(ok.is_ok(), "{:?}", ok.problems);
        let wrong = validate_object("common/scripted_variables", "@my_cost", "@other = 100", None, &[], None);
        assert!(!wrong.is_ok());
    }

    #[test]
    fn validates_localisation_files() {
        let ok = validate_file(
            "localisation/english/x_l_english.yml",
            "l_english:\n key:0 \"Text\" # a note\n key2:0 \"Two\"\n key3: \"No version\"",
            None,
            &[],
            None,
        );
        assert!(ok.is_ok(), "{:?}", ok.problems);

        for bad in [
            "english:\n key:0 \"Text\"",
            "l_english:\n key:0 \"Text",
            "key:0 \"Text\"",
            "l_english:\n key:zero \"Text\"",
            "l_english:\n key:0 Text",
            "l_english:\n key:0 \"a \"quote\" inside\"",
        ] {
            let res = validate_file("localisation/english/x_l_english.yml", bad, None, &[], None);
            assert!(!res.is_ok(), "{bad}: {:?}", res.problems);
        }
    }

    #[test]
    fn brace_check_honours_escaped_quotes_in_strings() {
        let path = "common/buildings/t.txt";
        let ok = validate_file(path, "building_lab = { desc = \"he said \\\"hi\\\" }\" }", None, &[], None);
        assert!(ok.is_ok(), "{:?}", ok.problems);

        let escaped_backslash = validate_file(path, "building_lab = { desc = \"path\\\\\" }", None, &[], None);
        assert!(escaped_backslash.is_ok(), "{:?}", escaped_backslash.problems);
    }

    #[test]
    fn brace_check_accepts_a_string_holding_only_an_escaped_quote() {
        let ok = validate_file("common/buildings/t.txt", "a = { d = \"\\\"\" }", None, &[], None);
        assert!(ok.is_ok(), "{:?}", ok.problems);
    }

    #[test]
    fn localisation_comment_starts_after_an_escaped_quote() {
        assert_eq!(localisation_without_comment("key:0 \"a \\\" # b\" # note"), "key:0 \"a \\\" # b\" ");
    }

    #[test]
    fn brace_check_still_reports_real_imbalance_after_escaped_quotes() {
        let path = "common/buildings/t.txt";
        let missing = validate_file(path, "building_lab = { desc = \"a \\\" b\"", None, &[], None);
        assert!(
            missing.problems.iter().any(|p| p.message.contains("missing 1 closing brace")),
            "{:?}",
            missing.problems
        );

        let early = validate_file(path, "desc = \"a \\\" }\" }", None, &[], None);
        assert!(
            early.problems.iter().any(|p| p.message.contains("unexpected closing brace")),
            "{:?}",
            early.problems
        );
    }

    #[test]
    fn allows_legitimate_and_or_restructuring() {
        let v = src("Vanilla", "building_lab = { potential = { exists = owner } }");
        let a = src("Mod A", "building_lab = { potential = { exists = owner is_ai = no } }");
        let b = src("Mod B", "building_lab = { potential = { exists = owner has_building = b1 } }");
        let merged = "building_lab = { potential = { exists = owner AND = { is_ai = no has_building = b1 } } }";
        let res = validate_object("common/buildings", "building_lab", merged, Some(&v), &[a, b], None);
        assert!(res.is_ok(), "{:?}", res.problems);
    }

    #[test]
    fn treats_ethic_spellings_as_equivalent() {
        let v = src(
            "Vanilla",
            "interference = { option = { valid = { NOR = { is_pacifist = yes is_xenophile = yes is_fanatic_xenophobe = yes } } } }",
        );
        let m = src(
            "Mod",
            "interference = { option = { valid = { NOR = { has_ethic = ethic_pacifist has_ethic = ethic_fanatic_pacifist has_ethic = ethic_xenophile has_ethic = ethic_fanatic_xenophile has_ethic = ethic_fanatic_xenophobe } } } }",
        );
        let merged = "interference = { option = { valid = { NOR = { is_pacifist = yes is_xenophile = yes is_fanatic_xenophobe = yes } } } }";
        let res = validate_object("common/policies", "interference", merged, Some(&v), &[m], None);
        assert!(res.is_ok(), "{:?}", res.problems);
    }

    #[test]
    fn treats_flat_negations_as_a_nor_block() {
        let v = src("Vanilla", "policy = { option = { ai_weight = { modifier = { is_ai = yes } } } }");
        let m = src(
            "Mod",
            "policy = { option = { ai_weight = { modifier = { is_ai = yes NOR = { is_militarist = yes is_xenophobe = yes } } } } }",
        );
        let merged = "policy = { option = { ai_weight = { modifier = { is_ai = yes is_militarist = no is_xenophobe = no } } } }";
        let res = validate_object("common/policies", "policy", merged, Some(&v), &[m], None);
        assert!(res.is_ok(), "{:?}", res.problems);
    }

    #[test]
    fn treats_a_script_value_choice_as_a_priority_pick() {
        let v = src("Vanilla", "agenda = { add_resource = { mult = value:count_assigned_priests } }");
        let m = src("Mod", "agenda = { add_resource = { mult = value:country_assigned_priests } }");
        let merged = "agenda = { add_resource = { mult = value:count_assigned_priests } }";
        let res = validate_object("common/council_agendas", "agenda", merged, Some(&v), &[m], None);
        assert!(res.is_ok(), "{:?}", res.problems);
    }

    #[test]
    fn reports_a_dropped_event_option() {
        let v = src("Vanilla", "country_event = { id = x.1 option = { name = a } }");
        let m = src("Mod", "country_event = { id = x.1 option = { name = a } option = { name = extra } }");
        let bad = "country_event = { id = x.1 option = { name = a } }";
        let res = validate_object("events", "x.1", bad, Some(&v), &[m], None);
        assert!(res.problems.iter().any(|p| p.kind == ProblemKind::DroppedAddition), "{:?}", res.problems);
    }

    #[test]
    fn detects_redundant_merge_identical_to_winning_source() {
        let stub = Source {
            label: "PD Cryo".into(),
            file: "common/scripted_effects/!_pd_exotic_compat.txt".into(),
            text: "pd_add_ammonia_atmosphere_effect = {}".into(),
        };
        let real = Source {
            label: "PD Exotic".into(),
            file: "common/scripted_effects/pd_exotic_compat_effects.txt".into(),
            text: "pd_add_ammonia_atmosphere_effect = {\n\tadd_modifier = {\n\t\tmodifier = pd_ammonia_atmosphere\n\t\tdays = -1\n\t}\n}".into(),
        };
        let merged = "pd_add_ammonia_atmosphere_effect = { add_modifier = { modifier = pd_ammonia_atmosphere days = -1 } } # merged";
        assert_eq!(
            redundant_winner_label("common/scripted_effects", merged, &[stub.clone(), real.clone()]),
            Some("PD Exotic")
        );
        // If a non-winning source is chosen over a differing winner, it is not redundant.
        let other = Source {
            label: "PD Other".into(),
            file: "common/scripted_effects/zzz_pd_other.txt".into(),
            text: "pd_add_ammonia_atmosphere_effect = { add_modifier = { modifier = other_mod days = -1 } }".into(),
        };
        assert_eq!(redundant_winner_label("common/scripted_effects", merged, &[real, other]), None);
    }

    #[test]
    fn warns_on_three_or_more_same_key_definitions() {
        let stub = Source {
            label: "PD Cryo".into(),
            file: "common/scripted_effects/!_pd_exotic_compat.txt".into(),
            text: "pd_add_ammonia_atmosphere_effect = {}".into(),
        };
        let real = Source {
            label: "PD Exotic".into(),
            file: "common/scripted_effects/pd_exotic_compat_effects.txt".into(),
            text: "pd_add_ammonia_atmosphere_effect = { add_modifier = { modifier = pd_ammonia_atmosphere days = -1 } }".into(),
        };
        let merged = "pd_add_ammonia_atmosphere_effect = { add_modifier = { modifier = pd_ammonia_atmosphere days = -1 } }";
        let res = validate_object("common/scripted_effects", "pd_add_ammonia_atmosphere_effect", merged, None, &[stub, real], None);
        assert!(res.is_ok(), "warning must not fail is_ok: {:?}", res.problems);
        let warn = res
            .problems
            .iter()
            .find(|p| p.kind == ProblemKind::ManyDefinitions)
            .expect("expected ManyDefinitions warning");
        assert_eq!(warn.severity, Severity::Warning);
        assert!(warn.message.contains("!_pd_exotic_compat.txt"), "{}", warn.message);
        assert!(warn.message.contains("pd_exotic_compat_effects.txt"), "{}", warn.message);
        assert!(warn.message.contains("stub"), "{}", warn.message);
    }

    #[test]
    fn fails_loudly_on_dangling_covenant_patron_or_event_chain_refs() {
        let v = src("Vanilla", "disable_shroud_patrons = { end_event_chain = shroud_chain }");
        let bts = src("BTS", "disable_shroud_patrons = { if = { limit = { has_covenant_with_bts_patron = yes } } }");
        let mmp = src("MMP", "disable_shroud_patrons = { end_event_chain = robot_shroud_chain }");

        let valid = "disable_shroud_patrons = {\n\tend_event_chain = shroud_chain\n\tend_event_chain = robot_shroud_chain\n\tif = { limit = { has_covenant_with_bts_patron = yes } }\n}";
        let ok = validate_object(
            "common/scripted_effects",
            "disable_shroud_patrons",
            valid,
            Some(&v),
            &[bts.clone(), mmp.clone()],
            None,
        );
        assert!(ok.is_ok(), "{:?}", ok.problems);

        let dangling = "disable_shroud_patrons = {\n\tend_event_chain = shroud_chain\n\tend_event_chain = robot_shroud_chain\n\tif = { limit = { has_covenant_with_bts_patron = yes has_covenant = mmp_stale_patron } }\n}";
        let err = validate_object("common/scripted_effects", "disable_shroud_patrons", dangling, Some(&v), &[bts, mmp], None);
        assert!(!err.is_ok());
        assert!(
            err.problems
                .iter()
                .any(|p| p.kind == ProblemKind::DanglingReference && p.message.contains("mmp_stale_patron")),
            "{:?}",
            err.problems
        );
    }

    #[test]
    fn winner_index_respects_fios_and_same_path_vfs_replacement() {
        let mod_src = |label: &str, file: &str| Source {
            label: label.into(),
            file: file.into(),
            text: String::new(),
        };
        assert_eq!(
            winner_index("events", &[mod_src("M0", "events/MBS_events.txt"), mod_src("M1", "events/MBS_events.txt")]),
            Some(1)
        );
        assert_eq!(
            winner_index("events", &[mod_src("M0", "events/zz_late.txt"), mod_src("M1", "events/00_early.txt")]),
            Some(1)
        );
        assert_eq!(
            winner_index(
                "events",
                &[
                    mod_src("M0", "events/00_a.txt"),
                    mod_src("M1", "events/00_a.txt"),
                    mod_src("M2", "events/zz_b.txt"),
                ]
            ),
            Some(1)
        );
        // ASCII stem order even on Windows: uppercase ZZ_ (90) sorts BEFORE lowercase a_ (97).
        assert_eq!(
            winner_index(
                "common/buildings",
                &[
                    mod_src("M0", "common/buildings/ZZ_override.txt"),
                    mod_src("M1", "common/buildings/a_vanilla.txt")
                ]
            ),
            Some(1)
        );
        assert_eq!(
            winner_index("events", &[mod_src("M0", "events/a_vanilla.txt"), mod_src("M1", "events/ZZ_override.txt")]),
            Some(1)
        );
        assert_eq!(
            winner_index(
                "common/buildings",
                &[
                    mod_src("M0", "common/buildings/zz_override.txt"),
                    mod_src("M1", "common/buildings/a_vanilla.txt")
                ]
            ),
            Some(0)
        );
    }

    #[test]
    fn validates_localisation_case_headers_color_codes_and_suffixes() {
        let loc_src = Source {
            label: "Mod".into(),
            file: "localisation/english/my_mod_l_english.yml".into(),
            text: "l_english:\n my_mod_event.1.desc:0 \"§RRed§! §gGrey§! §GGreen§!\"".into(),
        };
        let obj_src = Source {
            label: "Mod".into(),
            file: "localisation/english/my_mod_l_english.yml".into(),
            text: "my_mod_event.1.desc:0 \"§RRed§! §gGrey§! §GGreen§!\"".into(),
        };

        // Exact key and exact color code casing pass.
        let ok = validate_object(
            "localisation",
            "l_english:my_mod_event.1.desc",
            "my_mod_event.1.desc:0 \"§RRed§! §gGrey§!\"",
            None,
            std::slice::from_ref(&obj_src),
            None,
        );
        assert!(ok.is_ok(), "{:?}", ok.problems);

        // Wrong-case localisation key triggers CaseMismatch in both object and file validation.
        let bad_obj_key = validate_object(
            "localisation",
            "l_english:my_mod_event.1.desc",
            "MY_MOD_EVENT.1.DESC:0 \"§RRed§!\"",
            None,
            std::slice::from_ref(&obj_src),
            None,
        );
        assert!(
            bad_obj_key.problems.iter().any(|p| p.kind == ProblemKind::CaseMismatch),
            "{:?}",
            bad_obj_key.problems
        );

        let bad_file_key = validate_file(
            "localisation/english/my_mod_l_english.yml",
            "l_english:\n MY_MOD_EVENT.1.DESC:0 \"§RRed§!\"",
            None,
            std::slice::from_ref(&loc_src),
            None,
        );
        assert!(
            bad_file_key
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("MY_MOD_EVENT.1.DESC")),
            "{:?}",
            bad_file_key.problems
        );

        // Wrong-case color code §r (source had §R) fails, while §g (present in source) passes.
        let bad_color_obj = validate_object(
            "localisation",
            "l_english:my_mod_event.1.desc",
            "my_mod_event.1.desc:0 \"§rRed§!\"",
            None,
            std::slice::from_ref(&obj_src),
            None,
        );
        assert!(
            bad_color_obj
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("§r")),
            "{:?}",
            bad_color_obj.problems
        );

        let bad_color_file = validate_file(
            "localisation/english/my_mod_l_english.yml",
            "l_english:\n my_mod_event.1.desc:0 \"§rRed§! §gGrey§!\"",
            None,
            std::slice::from_ref(&loc_src),
            None,
        );
        assert!(
            bad_color_file
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("§r")),
            "{:?}",
            bad_color_file.problems
        );
        assert!(
            !bad_color_file.problems.iter().any(|p| p.message.contains("§g")),
            "{:?}",
            bad_color_file.problems
        );

        // Previous-version sources are also checked for valid color codes.
        let prev = Source {
            label: "Old".into(),
            file: String::new(),
            text: "my_mod_event.1.desc:0 \"§BBlue§!\"".into(),
        };
        let prev_ok = validate_object_since(
            "localisation",
            "l_english:my_mod_event.1.desc",
            "my_mod_event.1.desc:0 \"§BBlue§!\"",
            None,
            &[prev],
            &[obj_src],
            None,
        );
        assert!(prev_ok.is_ok(), "{:?}", prev_ok.problems);

        // Case-mismatched language headers L_english: / l_English: are errors.
        for bad_hdr in ["L_english:\n k:0 \"Hi\"", "l_English:\n k:0 \"Hi\""] {
            let res = validate_file("localisation/english/my_mod_l_english.yml", bad_hdr, None, &[], None);
            assert!(
                res.problems.iter().any(|p| p.kind == ProblemKind::Structure),
                "expected Structure error for {bad_hdr:?}: {:?}",
                res.problems
            );
        }

        // Wrong-case _L_ENGLISH.yml / .YML suffix produces a CaseMismatch warning.
        for bad_path in ["localisation/english/my_mod_L_ENGLISH.yml", "localisation/english/my_mod_l_english.YML"] {
            let warn = validate_file(bad_path, "l_english:\n k:0 \"Hi\"", None, &[], None);
            assert!(warn.is_ok(), "suffix issue should be a warning: {:?}", warn.problems);
            assert!(
                warn.problems
                    .iter()
                    .any(|p| p.severity == Severity::Warning && p.kind == ProblemKind::CaseMismatch),
                "expected CaseMismatch warning for {bad_path}: {:?}",
                warn.problems
            );
        }
        let clean = validate_file("localisation/english/my_mod_l_english.yml", "l_english:\n k:0 \"Hi\"", None, &[], None);
        assert!(clean.problems.is_empty(), "{:?}", clean.problems);
    }

    #[test]
    fn detects_case_mismatches_in_macros_identifiers_keys_ui_and_paths() {
        // Scripted macro parameter call mismatch (DISTRICT vs declared `district` in default_params).
        let macro_call = validate_object(
            "common/scripted_effects",
            "test_fx",
            "test_fx = { add_district_and_planet_size_if_needed_effect_amount = { DISTRICT = district_city amount = 1 } }",
            None,
            &[],
            None,
        );
        assert!(
            macro_call
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("DISTRICT")),
            "{:?}",
            macro_call.problems
        );

        // Macro placeholders ($PARAM$, [[PARAM]), flags, variables, event IDs, event targets, and keys.
        let s_var = src(
            "Mod",
            "@MyVar = 2\nmy_trait = {\n\t[[PARAM] set_country_flag = MyFlag ]\n\tset_variable = { which = MyVar value = @MyVar }\n\tsave_event_target_as = MyTarget\n\tamount = $PARAM$\n}",
        );
        let bad_merged = "@MyVar = 2\nMY_TRAIT = {\n\t[[param] set_country_flag = myflag ]\n\tset_variable = { which = myvar value = @myvar }\n\tsave_event_target_as = mytarget\n\tamount = $param$\n}";
        let res = validate_object("common/traits", "my_trait", bad_merged, None, &[s_var], None);
        let msgs: Vec<&str> = res
            .problems
            .iter()
            .filter(|p| p.kind == ProblemKind::CaseMismatch)
            .map(|p| p.message.as_str())
            .collect();
        for expected_fragment in ["`MY_TRAIT`", "`param`", "`myflag`", "`myvar`", "`@myvar`", "`mytarget`"] {
            assert!(msgs.iter().any(|m| m.contains(expected_fragment)), "missing {expected_fragment} in {msgs:?}");
        }

        // Case-mismatched top-level @variable definition fails with CaseMismatch as well as Structure.
        let var_src = src("Mod", "@MyVar = 5");
        let bad_var_obj = validate_object("common/scripted_variables", "@MyVar", "@myvar = 5", None, &[var_src], None);
        assert!(
            bad_var_obj
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("@myvar")),
            "{:?}",
            bad_var_obj.problems
        );

        // Event ID case mismatch in object merge.
        let ev_src = Source {
            label: "Mod".into(),
            file: "events/e.txt".into(),
            text: "country_event = { id = MyMod.1 is_triggered_only = yes }".into(),
        };
        let bad_ev = validate_object(
            "events",
            "MyMod.1",
            "country_event = { id = mymod.1 is_triggered_only = yes }",
            None,
            &[ev_src],
            None,
        );
        assert!(
            bad_ev
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("mymod.1")),
            "{:?}",
            bad_ev.problems
        );

        // Logic blocks (AND/OR/NOT) and yes/no outside inline_script must not false-positive.
        let logic_src = src("Mod", "x = { if = { limit = { AND = { is_ai = no } NOT = { has_ethic = ethic_fanatic } } } }");
        let logic_merged = "x = { if = { limit = { and = { is_ai = NO } not = { has_ethic = ethic_fanatic } } } }";
        let logic_ok = validate_object("common/buildings", "x", logic_merged, None, &[logic_src], None);
        assert!(
            !logic_ok.problems.iter().any(|p| p.kind == ProblemKind::CaseMismatch),
            "logic blocks and non-inline yes/no must not trigger CaseMismatch: {:?}",
            logic_ok.problems
        );

        // UI / graphics identifiers (.gfx, .gui, .asset) and file paths / inline_script params.
        let gfx_src = Source {
            label: "Mod".into(),
            file: "interface/test.gfx".into(),
            text: "spriteTypes = { spriteType = { name = \"GFX_MySprite\" texturefile = \"gfx/Interface/Icon.dds\" } }".into(),
        };
        let gfx_bad = validate_file(
            "interface/test.gfx",
            "spriteTypes = { spriteType = { name = \"GFX_mysprite\" texturefile = \"gfx/interface/icon.dds\" } }",
            None,
            &[gfx_src],
            None,
        );
        assert!(
            gfx_bad
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("GFX_mysprite")),
            "{:?}",
            gfx_bad.problems
        );
        assert!(
            gfx_bad
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("gfx/interface/icon.dds")),
            "{:?}",
            gfx_bad.problems
        );

        let gui_src = Source {
            label: "Mod".into(),
            file: "interface/test.gui".into(),
            text: "guiTypes = { containerWindowType = { name = \"My_Window\" } }".into(),
        };
        let gui_bad = validate_file(
            "interface/test.gui",
            "guiTypes = { containerWindowType = { name = \"my_window\" } }",
            None,
            &[gui_src],
            None,
        );
        assert!(
            gui_bad
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("my_window")),
            "{:?}",
            gui_bad.problems
        );

        let asset_src = Source {
            label: "Mod".into(),
            file: "gfx/models/test.asset".into(),
            text: "entity = { name = \"My_Entity\" }".into(),
        };
        let asset_bad = validate_file("gfx/models/test.asset", "entity = { name = \"my_entity\" }", None, &[asset_src], None);
        assert!(
            asset_bad
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("my_entity")),
            "{:?}",
            asset_bad.problems
        );

        let inline_src = Source {
            label: "Mod".into(),
            file: "common/pop_factions/f.txt".into(),
            text: "imperialist = { inline_script = { script = MECR/Factions/x YES = YES } }".into(),
        };
        let inline_bad = validate_object(
            "common/pop_factions",
            "imperialist",
            "imperialist = { inline_script = { script = MECR/factions/x YES = yes } }",
            None,
            &[inline_src],
            None,
        );
        assert!(
            inline_bad
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("MECR/factions/x")),
            "{:?}",
            inline_bad.problems
        );
        assert!(
            inline_bad
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("`yes`")),
            "{:?}",
            inline_bad.problems
        );
    }

    #[test]
    fn validates_4_6_2_building_trigger_and_script_value_syntax() {
        let s = Source {
            label: "Mod".into(),
            file: "common/buildings/00_b.txt".into(),
            text: "b = {\n\tcan_demolish = { owner? = { has_country_flag = MyFlag } }\n\tadditional_ai_weight = value:my_ai_weight\n}".into(),
        };

        let ok = validate_object("common/buildings", "b", &s.text, None, std::slice::from_ref(&s), None);
        assert!(ok.is_ok(), "{:?}", ok.problems);

        let dup = validate_object(
            "common/buildings",
            "b",
            "b = {\n\tcan_demolish = no\n\tcan_demolish = { owner? = { has_country_flag = MyFlag } }\n\tadditional_ai_weight = value:my_ai_weight\n}",
            None,
            std::slice::from_ref(&s),
            None,
        );
        assert!(
            dup.problems
                .iter()
                .any(|p| p.kind == ProblemKind::DuplicateScalarKey && p.message.contains("can_demolish")),
            "{:?}",
            dup.problems
        );

        let bad_case = validate_object(
            "common/buildings",
            "b",
            "b = {\n\tcan_demolish = { owner? = { has_country_flag = MyFlag } }\n\tadditional_ai_weight = value:MY_AI_WEIGHT\n}",
            None,
            &[s],
            None,
        );
        assert!(
            bad_case
                .problems
                .iter()
                .any(|p| p.kind == ProblemKind::CaseMismatch && p.message.contains("value:MY_AI_WEIGHT")),
            "{:?}",
            bad_case.problems
        );
    }
}
