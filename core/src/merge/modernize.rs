//! Rewrites the old two-step scope check into the optional scope the current
//! game uses, so AI answers can't carry the older syntax into a merge:
//!
//! ```text
//! exists = owner                owner? = { has_x = yes }
//! owner = { has_x = yes }
//! ```
//!
//! The edit is textual: only the `exists` line goes and the scope's key gains
//! a `?`, so comments, indentation and everything else stay as written.
//!
//! # When a block is rewritten
//!
//! Within one block, `exists = S` is paired with the sibling blocks `S = { .. }`
//! when `S` is a plain identifier (`owner`, `space_owner`, `capital_scope`;
//! not a dotted chain, `scope:x`, `event_target:x`, `yes`, `no`, `this`,
//! `root` or a `prev`/`from` chain). Every
//! `exists = S` of the block is removed and every `S = { .. }` becomes
//! `S? = { .. }`. The result reads "if `S` exists, check or do this", which
//! holds the same as the old pair as long as the block ANDs its children.
//!
//! A block is left alone when:
//! - its key is `OR`, `NOR`, `NOT` or `NAND`: the children are not ANDed
//!   (a `NOT` with several children is a NOR), so merging two of them into one
//!   changes what the block means;
//! - its key is `calc_true_if`, which counts its true children, so folding two
//!   children into one changes the count;
//! - `S` is also assigned a non-block value in the block (`S = yes`), which
//!   would lose the `exists` guard;
//! - a sibling outside the pair reaches through `S` (`S.is_ai = yes`, or
//!   `S` as a value), which relied on the `exists` guard;
//! - there is no `S = { .. }` sibling at all.
//!
//! Every other block, including `potential`, `allow`, `limit`, `trigger`,
//! `AND`, the body of a `count_`/`any_`/`every_`/`random_` iterator, and the
//! top level of a file, has AND semantics and is rewritten.
//!
//! The rewrite is idempotent, and it returns its input unchanged if either the
//! input or the result fails to parse.

use std::sync::RwLock;

use crate::paradox::script;

/// The first game version with optional scopes (`S? = { .. }`).
const OPTIONAL_SCOPES_SINCE: (u64, u64) = (4, 6);

/// Blocks whose children are not simply ANDed.
const NOT_AND: [&str; 5] = ["or", "nor", "not", "nand", "calc_true_if"];

static GAME_VERSION: RwLock<Option<String>> = RwLock::new(None);

/// Records the installed game's version for [`enabled`] when a merge doesn't
/// carry its own.
pub fn set_game_version(version: Option<&str>) {
    if let Ok(mut current) = GAME_VERSION.write() {
        *current = version.map(str::to_owned);
    }
}

fn parse_version(version: &str) -> Option<(u64, u64)> {
    let mut parts = version.trim().trim_start_matches(['v', 'V']).split('.').map(|p| p.trim().parse::<u64>());
    match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => Some((major, minor)),
        (Some(Ok(major)), None) => Some((major, 0)),
        _ => None,
    }
}

fn version_at_least(version: &str) -> bool {
    parse_version(version).is_some_and(|v| v >= OPTIONAL_SCOPES_SINCE)
}

/// Whether the current game has optional scopes: the base text itself uses
/// one, or the game version is new enough. `version` is the merge's own; when
/// it is missing or unreadable the installed game's version is used.
pub fn enabled(version: Option<&str>, base: &[&str]) -> bool {
    if base.iter().any(|text| uses_optional_scope(text)) {
        return true;
    }
    let known = version.filter(|v| parse_version(v).is_some());
    let installed = GAME_VERSION.read().ok().and_then(|v| v.clone());
    known.map(str::to_owned).or(installed).is_some_and(|v| version_at_least(&v))
}

/// Whether `text` has a `word? = ...` assignment.
pub fn uses_optional_scope(text: &str) -> bool {
    let Some(tokens) = tokenize(text) else {
        return false;
    };
    tokens.windows(2).any(|w| {
        matches!(
            (&w[0].kind, &w[1].kind),
            (Kind::Word(key), Kind::Op(op)) if op == "=" && key.len() > 1 && key.ends_with('?')
        )
    })
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Word(String),
    Quoted,
    Op(String),
    Open,
    Close,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: Kind,
    start: usize,
    end: usize,
}

/// Mirrors the lexer of [`script::parse`], keeping byte ranges.
fn tokenize(src: &str) -> Option<Vec<Tok>> {
    let mut out = Vec::new();
    let mut chars = src.char_indices().peekable();
    while let Some(&(start, c)) = chars.peek() {
        if c.is_whitespace() || c == '\u{feff}' {
            chars.next();
        } else if c == '#' {
            while chars.peek().is_some_and(|&(_, c)| c != '\n') {
                chars.next();
            }
        } else if c == '{' || c == '}' {
            chars.next();
            let kind = if c == '{' { Kind::Open } else { Kind::Close };
            out.push(Tok { kind, start, end: start + 1 });
        } else if c == '"' {
            chars.next();
            let mut closed = false;
            let mut end = start + 1;
            while let Some((i, c)) = chars.next() {
                end = i + c.len_utf8();
                if c == '\\' {
                    if let Some((j, d)) = chars.next() {
                        end = j + d.len_utf8();
                    }
                } else if c == '"' {
                    closed = true;
                    break;
                }
            }
            if !closed {
                return None;
            }
            out.push(Tok {
                kind: Kind::Quoted,
                start,
                end,
            });
        } else if matches!(c, '=' | '<' | '>' | '!' | '?') {
            chars.next();
            let mut op = c.to_string();
            let mut end = start + 1;
            if let Some(&(i, '=')) = chars.peek() {
                if c != '=' {
                    chars.next();
                    op.push('=');
                    end = i + 1;
                }
            } else if matches!(c, '!' | '?') {
                return None;
            }
            out.push(Tok {
                kind: Kind::Op(op),
                start,
                end,
            });
        } else {
            let mut word = String::new();
            let mut end = start;
            while let Some(&(i, c)) = chars.peek() {
                let mut rest = chars.clone();
                rest.next();
                let next_is_eq = rest.peek().is_some_and(|&(_, n)| n == '=');
                if c.is_whitespace() || matches!(c, '{' | '}' | '=' | '<' | '>' | '#' | '"') || (matches!(c, '!' | '?') && next_is_eq) {
                    break;
                }
                word.push(c);
                end = i + c.len_utf8();
                chars.next();
            }
            out.push(Tok {
                kind: Kind::Word(word),
                start,
                end,
            });
        }
    }
    Some(out)
}

#[derive(Debug)]
enum Val {
    Scalar,
    Block(Vec<Entry>),
}

#[derive(Debug)]
struct Entry {
    /// Token index of the key, if this is an assignment.
    key: Option<usize>,
    op_is_eq: bool,
    val: Val,
    /// Token range of the whole entry.
    first: usize,
    last: usize,
}

struct Tree<'a> {
    toks: &'a [Tok],
    at: usize,
}

impl Tree<'_> {
    fn entries(&mut self, nested: bool) -> Option<Vec<Entry>> {
        let mut out = Vec::new();
        loop {
            let tok = self.toks.get(self.at)?;
            let first = self.at;
            match &tok.kind {
                Kind::Close => {
                    return if nested {
                        self.at += 1;
                        Some(out)
                    } else {
                        None
                    };
                }
                Kind::Op(_) => return None,
                Kind::Open => {
                    self.at += 1;
                    let kids = self.entries(true)?;
                    out.push(Entry {
                        key: None,
                        op_is_eq: false,
                        val: Val::Block(kids),
                        first,
                        last: self.at - 1,
                    });
                }
                Kind::Word(_) | Kind::Quoted => {
                    if let Some(Tok { kind: Kind::Op(op), .. }) = self.toks.get(self.at + 1) {
                        let op_is_eq = op == "=";
                        self.at += 2;
                        let val = match &self.toks.get(self.at)?.kind {
                            Kind::Open => {
                                self.at += 1;
                                Val::Block(self.entries(true)?)
                            }
                            Kind::Word(_) | Kind::Quoted => {
                                self.at += 1;
                                Val::Scalar
                            }
                            _ => return None,
                        };
                        out.push(Entry {
                            key: Some(first),
                            op_is_eq,
                            val,
                            first,
                            last: self.at - 1,
                        });
                    } else {
                        self.at += 1;
                        out.push(Entry {
                            key: None,
                            op_is_eq: false,
                            val: Val::Scalar,
                            first,
                            last: first,
                        });
                    }
                }
            }
            if !nested && self.at >= self.toks.len() {
                return Some(out);
            }
        }
    }
}

/// A simple scope link: one identifier, not `yes`/`no`.
fn scope_name(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !word.eq_ignore_ascii_case("yes")
        && !word.eq_ignore_ascii_case("no")
        && !system_scope(word)
}

/// `this`, `root`, and the `prev`/`from` chains: scopes the game always has,
/// which aren't optional links.
fn system_scope(word: &str) -> bool {
    let w = word.to_ascii_lowercase();
    let chain = |name: &str| !w.is_empty() && w.len().is_multiple_of(name.len()) && w.as_bytes().chunks(name.len()).all(|c| c == name.as_bytes());
    w == "this" || w == "root" || chain("from") || chain("prev")
}

struct Rewriter<'a> {
    src: &'a str,
    toks: &'a [Tok],
    edits: Vec<(usize, usize, String)>,
    converted: usize,
}

impl Rewriter<'_> {
    fn word(&self, tok: usize) -> Option<&str> {
        match &self.toks[tok].kind {
            Kind::Word(w) => Some(w),
            _ => None,
        }
    }

    fn block(&mut self, parent: Option<&str>, entries: &[Entry]) {
        if !parent.is_some_and(|p| NOT_AND.iter().any(|n| p.eq_ignore_ascii_case(n))) {
            self.pairs(entries);
        }
        for e in entries {
            if let Val::Block(kids) = &e.val {
                let key = e.key.and_then(|k| self.word(k)).map(str::to_owned);
                self.block(key.as_deref(), kids);
            }
        }
    }

    fn pairs(&mut self, entries: &[Entry]) {
        let mut done: Vec<String> = Vec::new();
        for e in entries {
            let Some(name) = self.exists_target(e) else { continue };
            if done.iter().any(|d| d.eq_ignore_ascii_case(&name)) {
                continue;
            }
            let same = |k: Option<usize>| k.and_then(|k| self.word(k)).is_some_and(|w| w == name);
            let blocks: Vec<&Entry> = entries.iter().filter(|o| same(o.key) && o.op_is_eq && matches!(o.val, Val::Block(_))).collect();
            let loose = entries.iter().any(|o| same(o.key) && !(o.op_is_eq && matches!(o.val, Val::Block(_))));
            if blocks.is_empty() || loose {
                continue;
            }
            let guards: Vec<&Entry> = entries.iter().filter(|o| self.exists_target(o).is_some_and(|n| n == name)).collect();
            let paired = |o: &Entry| blocks.iter().chain(guards.iter()).any(|p| std::ptr::eq(*p, o));
            let others_reach = entries.iter().filter(|o| !paired(o)).any(|o| {
                self.toks[o.first..=o.last].iter().any(|t| match &t.kind {
                    Kind::Word(w) => w == &name || w.starts_with(&format!("{name}.")),
                    _ => false,
                })
            });
            if others_reach {
                continue;
            }
            for g in &guards {
                self.remove(g);
            }
            for b in &blocks {
                let key = &self.toks[b.key.unwrap()];
                let glued = self.src[key.end..].starts_with('=');
                let text = if glued { format!("{name}? ") } else { format!("{name}?") };
                self.edits.push((key.start, key.end, text));
            }
            self.converted += guards.len();
            done.push(name);
        }
    }

    /// The `S` of an `exists = S` entry.
    fn exists_target(&self, e: &Entry) -> Option<String> {
        if !e.op_is_eq || !matches!(e.val, Val::Scalar) || e.last != e.first + 2 {
            return None;
        }
        let key = self.word(e.key?)?;
        let value = self.word(e.last)?;
        (key.eq_ignore_ascii_case("exists") && scope_name(value)).then(|| value.to_owned())
    }

    /// Drops the entry, and its line too when nothing else is on it.
    fn remove(&mut self, e: &Entry) {
        let (mut start, mut end) = (self.toks[e.first].start, self.toks[e.last].end);
        let line_start = self.src[..start].rfind('\n').map_or(0, |i| i + 1);
        let line_end = self.src[end..].find('\n').map_or(self.src.len(), |i| end + i);
        let before_blank = self.src[line_start..start].trim().is_empty();
        let after_blank = self.src[end..line_end].trim().is_empty();
        if before_blank && after_blank {
            start = line_start;
            end = (line_end + 1).min(self.src.len());
        } else {
            let spaces = self.src[end..line_end].len() - self.src[end..line_end].trim_start().len();
            end += spaces;
        }
        self.edits.push((start, end, String::new()));
    }
}

/// Converts the old-style `exists = S` / `S = { .. }` pairs in `text`; returns
/// the new text and how many `exists` checks were folded away.
pub fn modernize(text: &str) -> (String, usize) {
    rewrite(text).unwrap_or_else(|| (text.to_owned(), 0))
}

fn rewrite(text: &str) -> Option<(String, usize)> {
    script::parse(text).ok()?;
    let toks = tokenize(text)?;
    let entries = Tree { toks: &toks, at: 0 }.entries(false)?;
    let mut rw = Rewriter {
        src: text,
        toks: &toks,
        edits: Vec::new(),
        converted: 0,
    };
    rw.block(None, &entries);
    if rw.converted == 0 {
        return None;
    }
    let mut edits = rw.edits;
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut out = text.to_owned();
    for (start, end, replacement) in edits {
        out.replace_range(start..end, &replacement);
    }
    script::parse(&out).ok()?;
    Some((out, rw.converted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_the_pair_into_an_optional_scope() {
        let src = "potential = {\n\texists = owner\n\towner = { has_covenant_with_bts_patron = yes }\n}\n";
        let (out, n) = modernize(src);
        assert_eq!(out, "potential = {\n\towner? = { has_covenant_with_bts_patron = yes }\n}\n");
        assert_eq!(n, 1);
    }

    #[test]
    fn converts_every_block_of_the_same_scope() {
        let src = "allow = {\n\towner = { is_ai = no }\n\texists = owner\n\towner = { has_x = yes }\n}";
        let (out, n) = modernize(src);
        assert_eq!(out, "allow = {\n\towner? = { is_ai = no }\n\towner? = { has_x = yes }\n}");
        assert_eq!(n, 1);
    }

    #[test]
    fn works_when_exists_comes_after_the_block() {
        let src = "trigger = {\n\tcontroller = { has_x = yes }\n\texists = controller\n}";
        assert_eq!(modernize(src).0, "trigger = {\n\tcontroller? = { has_x = yes }\n}");
    }

    #[test]
    fn converts_nested_blocks_and_keeps_the_rest_untouched() {
        let src = "a = {\n\t# keep me\n\tlimit = {\n\t\texists = space_owner\n\t\tspace_owner = { is_ai = no }\n\t}\n\tfoo = bar\n}";
        let (out, _) = modernize(src);
        assert_eq!(out, "a = {\n\t# keep me\n\tlimit = {\n\t\tspace_owner? = { is_ai = no }\n\t}\n\tfoo = bar\n}");
    }

    #[test]
    fn leaves_or_blocks_alone() {
        let src = "OR = {\n\texists = owner\n\towner = { has_x = yes }\n}";
        assert_eq!(modernize(src), (src.to_owned(), 0));
    }

    #[test]
    fn leaves_not_and_nor_blocks_alone() {
        let not = "NOT = {\n\texists = owner\n\towner = { has_x = yes }\n}";
        let nor = "NOR = {\n\texists = owner\n\towner = { has_x = yes }\n}";
        assert_eq!(modernize(not).1, 0);
        assert_eq!(modernize(nor).1, 0);
    }

    #[test]
    fn rewrites_inside_a_not_nested_in_an_and() {
        let src = "NOT = {\n\tAND = {\n\t\texists = owner\n\t\towner = { has_x = yes }\n\t}\n}";
        assert_eq!(modernize(src).0, "NOT = {\n\tAND = {\n\t\towner? = { has_x = yes }\n\t}\n}");
    }

    #[test]
    fn leaves_exists_without_a_sibling_block() {
        let src = "potential = {\n\texists = owner\n\thas_x = yes\n}";
        assert_eq!(modernize(src), (src.to_owned(), 0));
    }

    #[test]
    fn leaves_a_scope_assigned_a_plain_value() {
        let src = "potential = {\n\texists = owner\n\towner = yes\n\towner = { has_x = yes }\n}";
        assert_eq!(modernize(src), (src.to_owned(), 0));
    }

    #[test]
    fn leaves_dotted_chains_and_event_targets() {
        let dotted = "potential = {\n\texists = owner.capital_scope\n\towner.capital_scope = { has_x = yes }\n}";
        let target = "potential = {\n\texists = event_target:x\n\tevent_target:x = { has_x = yes }\n}";
        let flag = "potential = {\n\texists = yes\n\tyes = { has_x = yes }\n}";
        assert_eq!(modernize(dotted).1, 0);
        assert_eq!(modernize(target).1, 0);
        assert_eq!(modernize(flag).1, 0);
    }

    #[test]
    fn leaves_the_pair_when_a_sibling_relies_on_the_guard() {
        let src = "potential = {\n\texists = owner\n\towner = { has_x = yes }\n\towner.is_ai = no\n}";
        assert_eq!(modernize(src), (src.to_owned(), 0));
    }

    #[test]
    fn ignores_pairs_in_comments_and_strings() {
        let src = "potential = {\n\t# exists = owner\n\towner = { has_x = yes }\n\tdesc = \"exists = owner\"\n}";
        assert_eq!(modernize(src), (src.to_owned(), 0));
    }

    #[test]
    fn keeps_a_trailing_comment_of_the_removed_line() {
        let src = "potential = {\n\texists = owner # needed\n\towner = { has_x = yes }\n}";
        assert_eq!(modernize(src).0, "potential = {\n\t# needed\n\towner? = { has_x = yes }\n}");
    }

    #[test]
    fn modern_text_is_unchanged_and_the_rewrite_is_idempotent() {
        let modern = "potential = {\n\towner? = { has_x = yes }\n}";
        assert_eq!(modernize(modern), (modern.to_owned(), 0));
        let once = modernize("potential = {\n\texists = owner\n\towner = { has_x = yes }\n}").0;
        assert_eq!(modernize(&once), (once.clone(), 0));
    }

    #[test]
    fn unparsable_input_is_returned_as_is() {
        let src = "potential = {\n\texists = owner\n\towner = { has_x = yes }\n";
        assert_eq!(modernize(src), (src.to_owned(), 0));
    }

    #[test]
    fn tight_spacing_keeps_the_operator_separate() {
        let src = "potential = {\n\texists = owner\n\towner={ has_x = yes }\n}";
        assert_eq!(modernize(src).0, "potential = {\n\towner? ={ has_x = yes }\n}");
    }

    #[test]
    fn gate_follows_version_or_the_base_text() {
        assert!(enabled(Some("4.6"), &[]));
        assert!(enabled(Some("4.6.0"), &[]));
        assert!(enabled(Some("v4.6.1"), &[]));
        assert!(enabled(Some("4.10"), &[]));
        assert!(enabled(Some("5.0.2"), &[]));
        assert!(!enabled(Some("4.5.9"), &[]));
        assert!(!enabled(Some("3.14.1"), &[]));
        assert!(enabled(Some("4.5.2"), &["potential = { owner? = { is_ai = no } }"]));
        assert!(!enabled(Some("4.5.2"), &["potential = { exists = owner }"]));
    }

    #[test]
    fn an_unparsable_version_falls_back_to_the_installed_game() {
        set_game_version(Some("4.6.2"));
        let with_fallback = enabled(Some("not a version"), &[]);
        let own_version_wins = enabled(Some("4.5.0"), &[]);
        set_game_version(None);
        assert!(with_fallback);
        assert!(!own_version_wins);
    }

    #[test]
    fn leaves_system_scopes_alone() {
        for s in ["this", "root", "from", "fromfrom", "prev", "prevprevprev", "FROM"] {
            let src = format!("potential = {{\n\texists = {s}\n\t{s} = {{ has_x = yes }}\n}}");
            assert_eq!(modernize(&src), (src.clone(), 0), "{s}");
        }
        let src = "potential = {\n\texists = fromage\n\tfromage = { has_x = yes }\n}";
        assert_eq!(modernize(src).1, 1);
    }
}
