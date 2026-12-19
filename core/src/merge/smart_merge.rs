//! Field-level 3-way and 2-way Clausewitz Smart Merge for object conflicts.
//!
//! Adapted from Codex: Stellaris `patch/smart_merge.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::{HashMap, HashSet};

use sha2::{Digest, Sha256};

use super::conflicts;
use super::source::{self, Source};
use super::validate;
use crate::paradox::script::{self, Op, SpanToken, TokenKind};

/// Classification of one depth-1 field across base/left/right versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldStatus {
    Agreed,
    AutoLeft,
    AutoRight,
    AutoBoth,
    OnlyLeft,
    OnlyRight,
    RemovedLeft,
    RemovedRight,
    Conflict,
}

/// Which side to emit for a field in [`assemble`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldChoice {
    Left,
    Right,
    Both,
    Base,
    Omit,
}

/// One depth-1 Clausewitz field compared across layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeField {
    pub key: String,
    pub repeatable: bool,
    pub required: bool,
    pub status: FieldStatus,
    pub default_choice: FieldChoice,
    pub base_raw: Option<String>,
    pub left_raw: Option<String>,
    pub right_raw: Option<String>,
    pub both_raw: Option<String>,
    pub both_warning: Option<&'static str>,
}

/// Field counts summarizing a [`MergePreview`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MergeSummary {
    pub total: usize,
    pub agreed: usize,
    pub auto_merged: usize,
    pub conflicts: usize,
}

/// Result of analyzing two object versions (and an optional vanilla base) for
/// deterministic field-level merging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergePreview {
    pub supported: bool,
    pub reason: Option<String>,
    pub is_three_way: bool,
    pub header: String,
    pub footer: String,
    pub fields: Vec<MergeField>,
    pub summary: MergeSummary,
    pub default_merged_text: String,
    pub var_warnings: Vec<source::VarCollision>,
}

#[derive(Debug, Clone)]
struct Statement {
    key: String,
    raw: String,
    norm_hash: String,
    is_block: bool,
}

const BOTH_WARNING: &str = "Both sides modified or replaced this block; choosing Both may stack modifiers.";

fn check_eligibility(category: &str) -> Option<String> {
    let norm = category.trim_matches('/').to_ascii_lowercase();
    if norm == "localisation" || norm.starts_with("localisation/") {
        return Some("Localisation files are not supported by Smart Merge.".to_owned());
    }
    if norm == "common/defines" || norm.starts_with("common/defines/") {
        return Some("Defines files are not supported by Smart Merge.".to_owned());
    }
    if norm == "common/scripted_variables" || norm.starts_with("common/scripted_variables/") {
        return Some("Scripted variables files are not supported by Smart Merge.".to_owned());
    }
    if conflicts::repeats_across_files(category) {
        return Some(format!(
            "Folder '{category}' merges or repeats across files and is not eligible for Smart Merge."
        ));
    }
    None
}

fn is_events_category(category: &str, header_key: &str) -> bool {
    let norm = category.trim_matches('/').to_ascii_lowercase();
    let hk = header_key.to_ascii_lowercase();
    norm == "events" || norm.starts_with("events/") || hk == "event" || hk.ends_with("_event")
}

fn token_kind_tag(kind: TokenKind) -> &'static str {
    match kind {
        TokenKind::Atom => "A",
        TokenKind::Quoted => "Q",
        TokenKind::Op(Op::Eq) => "=",
        TokenKind::Op(Op::Lt) => "<",
        TokenKind::Op(Op::Gt) => ">",
        TokenKind::Op(Op::Le) => "<=",
        TokenKind::Op(Op::Ge) => ">=",
        TokenKind::Op(Op::Ne) => "!=",
        TokenKind::Op(Op::SafeEq) => "?=",
        TokenKind::Open => "{",
        TokenKind::Close => "}",
    }
}

fn hash_tokens(tokens: &[SpanToken], start: usize, end: usize) -> String {
    let mut hasher = Sha256::new();
    for tok in &tokens[start..end] {
        hasher.update(token_kind_tag(tok.kind).as_bytes());
        hasher.update(b"\0");
        hasher.update(tok.value.as_bytes());
        hasher.update(b"\0");
    }
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn slice_normalized(text: &str, start: usize, end: usize) -> String {
    let raw = &text[start..end];
    if !raw.contains('\n') {
        return raw.to_owned();
    }
    let line_start = text[..start].rfind('\n').map_or(0, |p| p + 1);
    let prefix = &text[line_start..start];
    let base_indent = if !prefix.is_empty() && prefix.chars().all(|c| c == ' ' || c == '\t') {
        prefix
    } else {
        ""
    };
    if base_indent.is_empty() {
        return raw.to_owned();
    }
    let mut out = Vec::new();
    for (idx, line) in raw.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if idx == 0 {
            out.push(line);
        } else {
            out.push(line.strip_prefix(base_indent).unwrap_or(line));
        }
    }
    out.join("\n")
}

fn extend_to_inline_comment(text: &str, end_pos: usize) -> usize {
    let bytes = text.as_bytes();
    let mut j = end_pos;
    while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
        j += 1;
    }
    if j < bytes.len() && bytes[j] == b'#' {
        match text[j..].find('\n') {
            None => return text.trim_end_matches('\r').len(),
            Some(rel) => {
                let nl = j + rel;
                return if nl > 0 && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
            }
        }
    }
    end_pos
}

fn leading_comment_start(text: &str, prev_end: usize, stmt_start: usize) -> usize {
    if prev_end >= stmt_start {
        return stmt_start;
    }
    let gap = &text[prev_end..stmt_start];
    if !gap.contains('#') {
        return stmt_start;
    }
    let mut pos = prev_end;
    for raw_line in gap.split_inclusive('\n') {
        let stripped = raw_line.trim_start_matches([' ', '\t']);
        if stripped.starts_with('#') {
            return pos + (raw_line.len() - stripped.len());
        }
        pos += raw_line.len();
    }
    stmt_start
}

fn coalesce_control_flow_chains(statements: Vec<Statement>) -> Vec<Statement> {
    let mut out = Vec::with_capacity(statements.len());
    let mut i = 0;
    while i < statements.len() {
        if statements[i].key.eq_ignore_ascii_case("if") {
            let mut j = i + 1;
            while j < statements.len() && matches!(statements[j].key.to_ascii_lowercase().as_str(), "else_if" | "else") {
                j += 1;
            }
            if j > i + 1 {
                let mut hasher = Sha256::new();
                let mut raws = Vec::with_capacity(j - i);
                for stmt in &statements[i..j] {
                    hasher.update(stmt.norm_hash.as_bytes());
                    hasher.update(b"\0");
                    raws.push(stmt.raw.as_str());
                }
                out.push(Statement {
                    key: statements[i].key.clone(),
                    raw: raws.join("\n"),
                    norm_hash: hasher.finalize().iter().map(|b| format!("{b:02x}")).collect(),
                    is_block: true,
                });
                i = j;
                continue;
            }
        }
        out.push(statements[i].clone());
        i += 1;
    }
    out
}

fn is_string_tok(kind: TokenKind) -> bool {
    matches!(kind, TokenKind::Atom | TokenKind::Quoted)
}

fn extract_block_statements(text: &str) -> Result<(String, String, String, Vec<Statement>), String> {
    let tokens = script::tokenize_spans(text).map_err(|e| format!("Malformed Clausewitz syntax: {e}"))?;
    if tokens.is_empty() {
        return Err("Empty Clausewitz block.".to_owned());
    }
    if tokens.len() < 4 || !is_string_tok(tokens[0].kind) || !matches!(tokens[1].kind, TokenKind::Op(_)) || tokens[2].kind != TokenKind::Open {
        return Err("Block does not start with a braced Clausewitz object.".to_owned());
    }
    let outer_close = script::find_matching_close(&tokens, 2).ok_or_else(|| "Unbalanced braces in Clausewitz block.".to_owned())?;
    if tokens.get(outer_close + 1).is_some_and(|t| t.kind == TokenKind::Close) {
        return Err("Unbalanced braces in Clausewitz block.".to_owned());
    }
    let header_key = tokens[0].value.clone();
    let header = text[tokens[0].start..tokens[2].end].to_owned();

    let mut statements = Vec::new();
    let mut prev_end = tokens[2].end;
    let mut i = 3;
    while i < outer_close {
        let tok = &tokens[i];
        if is_string_tok(tok.kind) && i + 1 < outer_close && matches!(tokens[i + 1].kind, TokenKind::Op(_)) {
            let key = tok.value.clone();
            if i + 2 >= outer_close {
                return Err("Malformed statement in Clausewitz block.".to_owned());
            }
            let val_tok = &tokens[i + 2];
            if val_tok.kind == TokenKind::Open {
                let close = script::find_matching_close(&tokens, i + 2)
                    .filter(|&c| c < outer_close)
                    .ok_or_else(|| "Unbalanced braces in Clausewitz block.".to_owned())?;
                let eff_start = leading_comment_start(text, prev_end, tok.start);
                let eff_end = extend_to_inline_comment(text, tokens[close].end);
                statements.push(Statement {
                    key,
                    raw: slice_normalized(text, eff_start, eff_end),
                    norm_hash: hash_tokens(&tokens, i, close + 1),
                    is_block: true,
                });
                prev_end = eff_end;
                i = close + 1;
                continue;
            }
            if val_tok.kind == TokenKind::Atom
                && matches!(val_tok.value.to_ascii_lowercase().as_str(), "rgb" | "hsv" | "hsv360")
                && i + 3 < outer_close
                && tokens[i + 3].kind == TokenKind::Open
            {
                let close = script::find_matching_close(&tokens, i + 3)
                    .filter(|&c| c < outer_close)
                    .ok_or_else(|| "Unbalanced braces in Clausewitz block.".to_owned())?;
                let eff_start = leading_comment_start(text, prev_end, tok.start);
                let eff_end = extend_to_inline_comment(text, tokens[close].end);
                statements.push(Statement {
                    key,
                    raw: slice_normalized(text, eff_start, eff_end),
                    norm_hash: hash_tokens(&tokens, i, close + 1),
                    is_block: false,
                });
                prev_end = eff_end;
                i = close + 1;
                continue;
            }
            if is_string_tok(val_tok.kind) {
                let eff_start = leading_comment_start(text, prev_end, tok.start);
                let eff_end = extend_to_inline_comment(text, val_tok.end);
                statements.push(Statement {
                    key,
                    raw: slice_normalized(text, eff_start, eff_end),
                    norm_hash: hash_tokens(&tokens, i, i + 3),
                    is_block: false,
                });
                prev_end = eff_end;
                i += 3;
                continue;
            }
            return Err("Malformed statement in Clausewitz block.".to_owned());
        }
        if is_string_tok(tok.kind) {
            let eff_start = leading_comment_start(text, prev_end, tok.start);
            let eff_end = extend_to_inline_comment(text, tok.end);
            statements.push(Statement {
                key: tok.value.clone(),
                raw: slice_normalized(text, eff_start, eff_end),
                norm_hash: hash_tokens(&tokens, i, i + 1),
                is_block: false,
            });
            prev_end = eff_end;
            i += 1;
            continue;
        }
        if tok.kind == TokenKind::Open {
            let close = script::find_matching_close(&tokens, i)
                .filter(|&c| c < outer_close)
                .ok_or_else(|| "Unbalanced braces in Clausewitz block.".to_owned())?;
            let eff_start = leading_comment_start(text, prev_end, tok.start);
            let eff_end = extend_to_inline_comment(text, tokens[close].end);
            let raw = slice_normalized(text, eff_start, eff_end);
            statements.push(Statement {
                key: raw.clone(),
                raw,
                norm_hash: hash_tokens(&tokens, i, close + 1),
                is_block: true,
            });
            prev_end = eff_end;
            i = close + 1;
            continue;
        }
        return Err("Unexpected token in Clausewitz block.".to_owned());
    }

    let trailing_gap = &text[prev_end..tokens[outer_close].start];
    let trailing_comments: Vec<&str> = trailing_gap.lines().map(str::trim).filter(|ln| ln.starts_with('#')).collect();
    let footer = if trailing_comments.is_empty() {
        "}".to_owned()
    } else {
        let mut lines: Vec<String> = trailing_comments.into_iter().map(|ln| format!("    {ln}")).collect();
        lines.push("}".to_owned());
        lines.join("\n")
    };
    Ok((header_key, header, footer, coalesce_control_flow_chains(statements)))
}

fn find_interleaved_repeated_key(statements: &[Statement]) -> Option<&str> {
    let mut closed: HashSet<String> = HashSet::new();
    let mut prev: Option<String> = None;
    for stmt in statements {
        let k = stmt.key.to_ascii_lowercase();
        if prev.as_deref() != Some(k.as_str()) {
            if closed.contains(&k) {
                return Some(stmt.key.as_str());
            }
            if let Some(p) = prev.replace(k) {
                closed.insert(p);
            }
        }
    }
    None
}

fn has_unquoted_comment(raw: Option<&str>) -> bool {
    let Some(raw) = raw else { return false };
    let mut in_quote = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quote {
            escaped = true;
        } else if ch == '"' {
            in_quote = !in_quote;
        } else if ch == '#' && !in_quote {
            return true;
        }
    }
    false
}

fn merge_footers(left_footer: &str, right_footer: &str) -> String {
    if left_footer == "}" && right_footer == "}" {
        return "}".to_owned();
    }
    if left_footer == "}" {
        return right_footer.to_owned();
    }
    if right_footer == "}" || left_footer == right_footer {
        return left_footer.to_owned();
    }
    let mut combined = Vec::new();
    for src in [left_footer, right_footer] {
        for ln in src.lines() {
            if ln.trim() != "}" && !combined.iter().any(|existing: &String| existing == ln) {
                combined.push(ln.to_owned());
            }
        }
    }
    combined.push("}".to_owned());
    combined.join("\n")
}

fn counts(occs: &[&Statement]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for o in occs {
        *map.entry(o.norm_hash.clone()).or_insert(0) += 1;
    }
    map
}

fn is_sub_multiset(sub: &HashMap<String, usize>, sup: &HashMap<String, usize>) -> bool {
    sub.iter().all(|(k, &v)| sup.get(k).copied().unwrap_or(0) >= v)
}

fn subtract_base<'a>(base: &[&Statement], side: &[&'a Statement]) -> Vec<&'a Statement> {
    let mut remaining = counts(base);
    let mut added = Vec::new();
    for &occ in side {
        if let Some(c) = remaining.get_mut(&occ.norm_hash)
            && *c > 0
        {
            *c -= 1;
            continue;
        }
        added.push(occ);
    }
    added
}

fn join_raw(occs: &[&Statement]) -> Option<String> {
    (!occs.is_empty()).then(|| occs.iter().map(|o| o.raw.as_str()).collect::<Vec<_>>().join("\n"))
}

fn hashes(occs: &[&Statement]) -> Option<Vec<String>> {
    (!occs.is_empty()).then(|| occs.iter().map(|o| o.norm_hash.clone()).collect())
}

fn build_union_both(base: &[&Statement], left: &[&Statement], right: &[&Statement]) -> String {
    let right_added = subtract_base(base, right);
    let left_added = subtract_base(base, left);
    let mut seen: HashSet<&str> = base.iter().chain(right_added.iter()).map(|o| o.norm_hash.as_str()).collect();
    let mut out: Vec<&str> = base.iter().chain(right_added.iter()).map(|o| o.raw.as_str()).collect();
    for occ in left_added {
        if seen.insert(occ.norm_hash.as_str()) {
            out.push(occ.raw.as_str());
        }
    }
    out.join("\n")
}

fn build_conflict_both(left: &[&Statement], right: &[&Statement]) -> String {
    let mut seen: HashSet<&str> = right.iter().map(|o| o.norm_hash.as_str()).collect();
    let mut out: Vec<&str> = right.iter().map(|o| o.raw.as_str()).collect();
    for occ in left {
        if seen.insert(occ.norm_hash.as_str()) {
            out.push(occ.raw.as_str());
        }
    }
    out.join("\n")
}

fn classify_field(key: &str, is_three_way: bool, is_events: bool, b_occs: &[&Statement], l_occs: &[&Statement], r_occs: &[&Statement]) -> MergeField {
    let block_hashes: HashSet<&str> = b_occs
        .iter()
        .chain(l_occs.iter())
        .chain(r_occs.iter())
        .filter(|o| o.is_block)
        .map(|o| o.norm_hash.as_str())
        .collect();
    let repeatable = b_occs.len() > 1 || l_occs.len() > 1 || r_occs.len() > 1 || block_hashes.len() > 1;
    let required = is_events && key == "id";

    let b_raw = join_raw(b_occs);
    let l_raw = join_raw(l_occs);
    let r_raw = join_raw(r_occs);
    let b_hash = hashes(b_occs);
    let l_hash = hashes(l_occs);
    let r_hash = hashes(r_occs);

    let mut both_raw = None;
    let mut both_warning = None;
    let (status, default_choice) = if is_three_way {
        let qualifies_auto_both = repeatable && !l_occs.is_empty() && !r_occs.is_empty() && l_hash != r_hash && {
            let bc = counts(b_occs);
            let lc = counts(l_occs);
            let rc = counts(r_occs);
            is_sub_multiset(&bc, &lc) && is_sub_multiset(&bc, &rc) && l_occs.len() > b_occs.len() && r_occs.len() > b_occs.len()
        };
        if qualifies_auto_both {
            both_raw = Some(build_union_both(b_occs, l_occs, r_occs));
            (FieldStatus::AutoBoth, FieldChoice::Both)
        } else if l_hash == r_hash {
            let choice = if has_unquoted_comment(r_raw.as_deref()) && !has_unquoted_comment(l_raw.as_deref()) {
                FieldChoice::Right
            } else {
                FieldChoice::Left
            };
            (FieldStatus::Agreed, choice)
        } else if l_hash == b_hash && r_hash != b_hash {
            if r_hash.is_none() {
                (FieldStatus::RemovedRight, FieldChoice::Omit)
            } else {
                (FieldStatus::AutoRight, FieldChoice::Right)
            }
        } else if r_hash == b_hash && l_hash != b_hash {
            if l_hash.is_none() {
                (FieldStatus::RemovedLeft, FieldChoice::Right)
            } else {
                (FieldStatus::AutoLeft, FieldChoice::Left)
            }
        } else {
            if repeatable && !l_occs.is_empty() && !r_occs.is_empty() {
                let candidate = build_conflict_both(l_occs, r_occs);
                if Some(candidate.as_str()) != l_raw.as_deref() && Some(candidate.as_str()) != r_raw.as_deref() {
                    both_raw = Some(candidate);
                    both_warning = Some(BOTH_WARNING);
                }
            }
            (FieldStatus::Conflict, FieldChoice::Right)
        }
    } else if l_hash == r_hash {
        let choice = if has_unquoted_comment(r_raw.as_deref()) && !has_unquoted_comment(l_raw.as_deref()) {
            FieldChoice::Right
        } else {
            FieldChoice::Left
        };
        (FieldStatus::Agreed, choice)
    } else if r_hash.is_none() {
        (FieldStatus::OnlyLeft, FieldChoice::Left)
    } else if l_hash.is_none() {
        (FieldStatus::OnlyRight, FieldChoice::Right)
    } else {
        if repeatable && (l_occs.iter().any(|o| o.is_block) && r_occs.iter().any(|o| o.is_block)) {
            let candidate = build_conflict_both(l_occs, r_occs);
            if Some(candidate.as_str()) != l_raw.as_deref() && Some(candidate.as_str()) != r_raw.as_deref() {
                both_raw = Some(candidate);
                both_warning = Some(BOTH_WARNING);
            }
        }
        (FieldStatus::Conflict, FieldChoice::Right)
    };

    MergeField {
        key: key.to_owned(),
        repeatable,
        required,
        status,
        default_choice,
        base_raw: b_raw,
        left_raw: l_raw,
        right_raw: r_raw,
        both_raw,
        both_warning,
    }
}

fn unsupported(is_three_way: bool, reason: impl Into<String>) -> MergePreview {
    MergePreview {
        supported: false,
        reason: Some(reason.into()),
        is_three_way,
        header: String::new(),
        footer: String::new(),
        fields: Vec::new(),
        summary: MergeSummary::default(),
        default_merged_text: String::new(),
        var_warnings: Vec::new(),
    }
}

/// Assembles a Clausewitz object block from `preview` and per-key `choices`,
/// preserving indentation inside multi-line quoted strings and validating the
/// result parses back to the expected object key.
pub fn assemble(preview: &MergePreview, choices: &HashMap<String, FieldChoice>, category: &str, key: &str) -> Result<String, String> {
    let mut body_lines: Vec<String> = Vec::new();
    for field in &preview.fields {
        let choice = choices.get(&field.key).copied().unwrap_or(field.default_choice);
        if choice == FieldChoice::Omit {
            if field.required {
                return Err(format!("Field '{}' is required and cannot be omitted.", field.key));
            }
            continue;
        }
        let selected = match choice {
            FieldChoice::Left => field.left_raw.as_deref(),
            FieldChoice::Right => field.right_raw.as_deref(),
            FieldChoice::Base => field.base_raw.as_deref(),
            FieldChoice::Both => field.both_raw.as_deref(),
            FieldChoice::Omit => None,
        };
        let Some(selected) = selected else { continue };
        let mut in_quote = false;
        for line in selected.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if in_quote {
                body_lines.push(line.to_owned());
            } else if !line.trim().is_empty() {
                body_lines.push(format!("    {line}"));
            } else {
                body_lines.push(String::new());
            }
            let mut escaped = false;
            for ch in line.chars() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' && in_quote {
                    escaped = true;
                } else if ch == '"' {
                    in_quote = !in_quote;
                } else if ch == '#' && !in_quote {
                    break;
                }
            }
        }
    }

    let assembled = if body_lines.is_empty() {
        format!("{}\n{}", preview.header, preview.footer)
    } else {
        format!("{}\n{}\n{}", preview.header, body_lines.join("\n"), preview.footer)
    };
    script::parse(&assembled).map_err(|e| format!("Assembled block failed syntax validation: {e}"))?;
    if !key.is_empty() && source::extract(category, key, &assembled).is_none() {
        return Err(format!("Assembled block no longer defines '{key}'."));
    }
    Ok(assembled)
}

/// Builds a 3-way (when `base_text` is `Some`) or 2-way field-level merge preview.
pub fn preview(
    category: &str,
    key: &str,
    left_text: &str,
    right_text: &str,
    base_text: Option<&str>,
    left_file_text: Option<&str>,
    right_file_text: Option<&str>,
) -> MergePreview {
    let is_three_way = base_text.is_some();
    if let Some(reason) = check_eligibility(category) {
        return unsupported(is_three_way, reason);
    }
    let (left_hkey, left_header, left_footer, left_stmts) = match extract_block_statements(left_text) {
        Ok(parts) => parts,
        Err(reason) => return unsupported(is_three_way, reason),
    };
    let (_, _, right_footer, right_stmts) = match extract_block_statements(right_text) {
        Ok(parts) => parts,
        Err(reason) => return unsupported(is_three_way, reason),
    };
    let base_stmts = if let Some(bt) = base_text {
        match extract_block_statements(bt) {
            Ok((_, _, _, stmts)) => stmts,
            Err(reason) => return unsupported(is_three_way, reason),
        }
    } else {
        Vec::new()
    };

    for (label, stmts) in [("Base", &base_stmts), ("Left", &left_stmts), ("Right", &right_stmts)] {
        if let Some(dup) = find_interleaved_repeated_key(stmts) {
            return unsupported(
                is_three_way,
                format!("{label} repeats '{dup}' around other statements; Smart Merge refuses to reorder non-contiguous statements."),
            );
        }
    }

    let mut base_grouped: HashMap<&str, Vec<&Statement>> = HashMap::new();
    let mut left_grouped: HashMap<&str, Vec<&Statement>> = HashMap::new();
    let mut right_grouped: HashMap<&str, Vec<&Statement>> = HashMap::new();
    let mut ordered_keys: Vec<&str> = Vec::new();
    let mut seen_keys: HashSet<&str> = HashSet::new();

    for s in &base_stmts {
        base_grouped.entry(&s.key).or_default().push(s);
        if seen_keys.insert(&s.key) {
            ordered_keys.push(&s.key);
        }
    }
    for s in &right_stmts {
        right_grouped.entry(&s.key).or_default().push(s);
        if seen_keys.insert(&s.key) {
            ordered_keys.push(&s.key);
        }
    }
    for s in &left_stmts {
        left_grouped.entry(&s.key).or_default().push(s);
        if seen_keys.insert(&s.key) {
            ordered_keys.push(&s.key);
        }
    }

    let is_events = is_events_category(category, &left_hkey);
    let fields: Vec<MergeField> = ordered_keys
        .into_iter()
        .map(|k| {
            let b = base_grouped.get(k).map(Vec::as_slice).unwrap_or(&[]);
            let l = left_grouped.get(k).map(Vec::as_slice).unwrap_or(&[]);
            let r = right_grouped.get(k).map(Vec::as_slice).unwrap_or(&[]);
            classify_field(k, is_three_way, is_events, b, l, r)
        })
        .collect();

    let agreed = fields.iter().filter(|f| f.status == FieldStatus::Agreed).count();
    let conflicts = fields.iter().filter(|f| f.status == FieldStatus::Conflict).count();
    let summary = MergeSummary {
        total: fields.len(),
        agreed,
        auto_merged: fields.len().saturating_sub(agreed + conflicts),
        conflicts,
    };

    let var_warnings = match (left_file_text, right_file_text) {
        (Some(lf), Some(rf)) => source::var_collisions(lf, left_text, rf, right_text),
        _ => Vec::new(),
    };

    let mut preview = MergePreview {
        supported: true,
        reason: None,
        is_three_way,
        header: left_header,
        footer: merge_footers(&left_footer, &right_footer),
        fields,
        summary,
        default_merged_text: String::new(),
        var_warnings,
    };
    match assemble(&preview, &HashMap::new(), category, key) {
        Ok(text) => preview.default_merged_text = text,
        Err(reason) => return unsupported(is_three_way, reason),
    }
    preview
}

/// Folds two or more mod versions sequentially with [`preview`]; returns the
/// validated merged script only when every step succeeds with zero field
/// conflicts and zero `@var` collisions.
pub fn merge_clean(category: &str, key: &str, vanilla: Option<&Source>, sources: &[Source], has_replace_path: bool) -> Option<String> {
    if sources.len() < 2 {
        return None;
    }
    let vanilla = if has_replace_path { None } else { vanilla };
    let base_text = vanilla.map(|v| v.text.as_str());
    let mut acc = sources[0].text.clone();
    for next in &sources[1..] {
        let p = preview(category, key, &acc, &next.text, base_text, None, None);
        if !p.supported || p.summary.conflicts > 0 || !p.var_warnings.is_empty() {
            return None;
        }
        acc = p.default_merged_text;
    }
    let checked = validate::validate_object_since(category, key, &acc, vanilla, &[], sources, None);
    checked.is_ok().then_some(checked.normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(label: &str, text: &str) -> Source {
        Source {
            label: label.into(),
            file: "f.txt".into(),
            text: text.into(),
        }
    }

    #[test]
    fn merges_three_way_disjoint_and_two_way_disjoint_fields() {
        let base = "b = {\n    cost = 100\n    tier = 1\n    flag = yes\n}";
        let left = "b = {\n    cost = 200 # left edit\n    tier = 1\n    flag = yes\n}";
        let right = "b = {\n    cost = 100\n    tier = 2\n    flag = yes\n}";
        let p = preview("common/buildings", "b", left, right, Some(base), None, None);
        assert!(p.supported);
        assert_eq!(p.summary.conflicts, 0);
        assert!(p.default_merged_text.contains("cost = 200 # left edit"));
        assert!(p.default_merged_text.contains("tier = 2"));

        let p2 = preview(
            "common/buildings",
            "b",
            "b = { a = 1 common = yes }",
            "b = { b = 2 common = yes }",
            None,
            None,
            None,
        );
        assert!(p2.supported && p2.summary.conflicts == 0);
        assert!(p2.default_merged_text.contains("a = 1") && p2.default_merged_text.contains("b = 2"));
    }

    #[test]
    fn coalesces_if_else_chains_and_refuses_interleaved_repeats() {
        let base = "ev = { id = x.1\n if = { limit = { a = 1 } set_flag = x }\n else = { set_flag = y } }";
        let left = "ev = { id = x.1\n if = { limit = { a = 2 } set_flag = x }\n else = { set_flag = y } }";
        let p = preview("events", "x.1", left, base, Some(base), None, None);
        assert!(p.supported && p.summary.conflicts == 0);
        assert!(p.fields.iter().find(|f| f.key == "id").unwrap().required);
        assert!(assemble(&p, &HashMap::from([("id".into(), FieldChoice::Omit)]), "events", "x.1").is_err());

        let interleaved = "b = { x = 1 y = 2 x = 3 }";
        let refused = preview("common/buildings", "b", interleaved, "b = { x = 1 y = 2 }", None, None, None);
        assert!(!refused.supported);
        assert!(refused.reason.unwrap().contains("repeats"));
    }

    #[test]
    fn unions_repeatable_blocks_and_preserves_multiline_strings_and_var_warnings() {
        let base = "b = {\n    tag = base\n}";
        let left = "b = {\n    tag = base\n    tag = left\n}";
        let right = "b = {\n    tag = base\n    tag = right\n}";
        let p = preview("common/buildings", "b", left, right, Some(base), None, None);
        assert!(p.supported && p.summary.conflicts == 0);
        let tag_field = p.fields.iter().find(|f| f.key == "tag").unwrap();
        assert_eq!(tag_field.status, FieldStatus::AutoBoth);
        assert!(p.default_merged_text.contains("tag = left") && p.default_merged_text.contains("tag = right"));

        let lf = "@c = 10\nb = { cost = @c }";
        let rf = "@c = 20\nb = { cost = @c }";
        let pv = preview("common/buildings", "b", "b = { cost = @c }", "b = { cost = @c }", None, Some(lf), Some(rf));
        assert_eq!(pv.var_warnings.len(), 1);

        let multi = "b = {\n    desc = \"line1\nRAW\"\n}";
        let pm = preview("common/buildings", "b", multi, multi, None, None, None);
        assert!(pm.default_merged_text.contains("line1\nRAW"), "{}", pm.default_merged_text);
    }

    #[test]
    fn rejects_ineligible_folders_and_folds_clean_sources() {
        assert!(!preview("localisation", "l_english:x", "x:0 \"a\"", "x:0 \"b\"", None, None, None).supported);
        assert!(!preview("common/defines", "N.X", "N = { X = 1 }", "N = { X = 2 }", None, None, None).supported);
        assert!(!preview("common/on_actions", "on_x", "on_x = {}", "on_x = {}", None, None, None).supported);

        let v = src("Vanilla", "b = { cost = 100 tier = 1 upkeep = 1 }");
        let a = src("A", "b = { cost = 200 tier = 1 upkeep = 1 }");
        let b = src("B", "b = { cost = 100 tier = 2 upkeep = 1 }");
        let c = src("C", "b = { cost = 100 tier = 1 upkeep = 3 }");
        let merged = merge_clean("common/buildings", "b", Some(&v), &[a, b, c], false).unwrap();
        assert!(merged.contains("cost = 200") && merged.contains("tier = 2") && merged.contains("upkeep = 3"));
    }
}
