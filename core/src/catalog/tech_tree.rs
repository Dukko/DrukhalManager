//! Technology tree graph builder, subgraph query, cycle detector, and
//! surgical Clausewitz rewriter using [`script::tokenize_spans`].
//!
//! Adapted from Codex: Stellaris `catalog/tech_tree.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::{HashMap, HashSet, VecDeque};

use super::CatalogEntry;
use super::loca::LocaMap;
use crate::paradox::script::{self, Entry, TokenKind, Value};

const LOGIC_KEYWORDS: &[&str] = &["OR", "NOR", "AND", "NOT"];

/// One resolved technology node in a [`TechGraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TechNode {
    pub id: String,
    pub name: String,
    pub description: String,
    pub area: String,
    pub tier: Option<u32>,
    pub category: Option<String>,
    pub cost: Option<String>,
    pub is_rare: bool,
    pub is_dangerous: bool,
    pub is_repeatable: bool,
    pub prerequisites: Vec<String>,
    pub has_complex_prerequisites: bool,
    pub winner_mod: String,
    pub winner_file: String,
    pub is_vanilla: bool,
    pub raw_script: String,
}

/// Directed prerequisite graph built from resolved `common/technology` entries.
#[derive(Debug, Clone, Default)]
pub struct TechGraph {
    pub nodes: HashMap<String, TechNode>,
    pub children: HashMap<String, Vec<String>>,
    pub max_tier: u32,
}

fn extract_prereqs(value: &Value, out: &mut Vec<String>, seen: &mut HashSet<String>, complex: &mut bool) {
    match value {
        Value::Scalar(s) => {
            if !LOGIC_KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(s)) && seen.insert(s.clone()) {
                out.push(s.clone());
            }
        }
        Value::Block(entries) => {
            for e in entries {
                match e {
                    Entry::Item(v) => extract_prereqs(v, out, seen, complex),
                    Entry::Assign { value: v, .. } => {
                        *complex = true;
                        extract_prereqs(v, out, seen, complex);
                    }
                }
            }
        }
    }
}

fn resolve_var<'a>(raw: &'a str, vars: &'a HashMap<String, String>) -> &'a str {
    let mut cur = raw;
    for _ in 0..8 {
        if !cur.starts_with('@') {
            break;
        }
        let Some(next) = vars.get(cur) else { break };
        cur = next.as_str();
    }
    cur
}

fn extract_inline_vars(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(entries) = script::parse(text) else {
        return map;
    };
    for e in entries {
        if let Entry::Assign {
            key, value: Value::Scalar(v), ..
        } = e
            && key.starts_with('@')
        {
            map.insert(key, v);
        }
    }
    map
}

/// Builds a [`TechGraph`] from resolved catalog entries and localisation.
pub fn build_tech_graph(entries: &[CatalogEntry], loca: &LocaMap, global_vars: &HashMap<String, String>) -> TechGraph {
    let mut nodes: HashMap<String, TechNode> = HashMap::new();
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut max_tier = 0u32;

    for entry in entries.iter().filter(|e| e.folder == "common/technology") {
        let mut vars = global_vars.clone();
        vars.extend(extract_inline_vars(&entry.raw_script));

        let Ok(parsed) = script::parse(&entry.raw_script) else {
            continue;
        };
        let Some(body) = parsed.iter().find_map(|e| match e {
            Entry::Assign {
                key, value: Value::Block(b), ..
            } if !key.starts_with('@') => Some(b.as_slice()),
            _ => None,
        }) else {
            continue;
        };

        let mut area = String::new();
        let mut tier = None;
        let mut category = None;
        let mut cost = None;
        let mut is_rare = false;
        let mut is_dangerous = false;
        let mut is_repeatable = false;
        let mut prerequisites = Vec::new();
        let mut prereq_seen = HashSet::new();
        let mut has_complex = false;

        for stmt in body {
            let Entry::Assign { key, value, .. } = stmt else { continue };
            match (key.to_ascii_lowercase().as_str(), value) {
                ("area", Value::Scalar(v)) => area = resolve_var(v, &vars).to_owned(),
                ("tier", Value::Scalar(v)) => {
                    let r = resolve_var(v, &vars);
                    if let Ok(t) = r.parse::<u32>() {
                        tier = Some(t);
                    }
                }
                ("cost", Value::Scalar(v)) => cost = Some(resolve_var(v, &vars).to_owned()),
                ("category", Value::Block(items)) => {
                    category = items.iter().find_map(|it| match it {
                        Entry::Item(Value::Scalar(s)) => Some(s.clone()),
                        _ => None,
                    });
                }
                ("category", Value::Scalar(v)) => category = Some(v.clone()),
                ("is_rare", Value::Scalar(v)) => is_rare = v.eq_ignore_ascii_case("yes"),
                ("is_dangerous", Value::Scalar(v)) => is_dangerous = v.eq_ignore_ascii_case("yes"),
                ("levels", Value::Scalar(v)) => {
                    let r = resolve_var(v, &vars);
                    is_repeatable = r == "-1" || r.parse::<i64>().is_ok_and(|n| n != 0 && n != 1);
                }
                ("prerequisites", v) => {
                    extract_prereqs(v, &mut prerequisites, &mut prereq_seen, &mut has_complex);
                }
                _ => {}
            }
        }

        if let Some(t) = tier {
            max_tier = max_tier.max(t);
        }

        let (name, description) = loca.resolve_entity("common/technology", &entry.id);
        nodes.insert(
            entry.id.clone(),
            TechNode {
                id: entry.id.clone(),
                name,
                description,
                area,
                tier,
                category,
                cost,
                is_rare,
                is_dangerous,
                is_repeatable,
                prerequisites,
                has_complex_prerequisites: has_complex,
                winner_mod: entry.winner_mod.clone(),
                winner_file: entry.winner_file.clone(),
                is_vanilla: entry.is_vanilla,
                raw_script: entry.raw_script.clone(),
            },
        );
    }

    for (id, node) in &nodes {
        for p in &node.prerequisites {
            children.entry(p.clone()).or_default().push(id.clone());
        }
    }
    for list in children.values_mut() {
        list.sort();
    }

    TechGraph { nodes, children, max_tier }
}

/// Returns a cycle-guarded ancestor + descendant subgraph around `focus_id` up
/// to `depth` hops in each direction.
pub fn get_tech_subgraph(graph: &TechGraph, focus_id: &str, depth: usize) -> Vec<String> {
    if !graph.nodes.contains_key(focus_id) {
        return Vec::new();
    }
    let mut keep = HashSet::from([focus_id.to_owned()]);
    let mut q_up = VecDeque::from([(focus_id.to_owned(), 0usize)]);
    while let Some((cur, d)) = q_up.pop_front() {
        if d >= depth {
            continue;
        }
        if let Some(node) = graph.nodes.get(&cur) {
            for p in &node.prerequisites {
                if graph.nodes.contains_key(p) && keep.insert(p.clone()) {
                    q_up.push_back((p.clone(), d + 1));
                }
            }
        }
    }
    let mut visited_down = HashSet::from([focus_id.to_owned()]);
    let mut q_down = VecDeque::from([(focus_id.to_owned(), 0usize)]);
    while let Some((cur, d)) = q_down.pop_front() {
        if d >= depth {
            continue;
        }
        if let Some(kids) = graph.children.get(&cur) {
            for k in kids {
                if visited_down.insert(k.clone()) {
                    keep.insert(k.clone());
                    q_down.push_back((k.clone(), d + 1));
                }
            }
        }
    }
    let mut out: Vec<String> = keep.into_iter().collect();
    out.sort();
    out
}

/// Checks whether assigning `proposed_prereqs` to `tech_id` introduces a
/// prerequisite cycle. Returns the cycle path if found.
pub fn detect_cycle(graph: &TechGraph, tech_id: &str, proposed_prereqs: &[String]) -> Option<Vec<String>> {
    let mut path = vec![tech_id.to_owned()];
    let mut visiting = HashSet::from([tech_id.to_owned()]);
    let mut done = HashSet::new();

    fn dfs(
        cur: &str,
        tech_id: &str,
        proposed: &[String],
        graph: &TechGraph,
        path: &mut Vec<String>,
        visiting: &mut HashSet<String>,
        done: &mut HashSet<String>,
    ) -> Option<Vec<String>> {
        let prereqs: &[String] = if cur == tech_id { proposed } else { &graph.nodes.get(cur)?.prerequisites };
        for p in prereqs {
            if visiting.contains(p) {
                let start = path.iter().position(|x| x == p).unwrap_or(0);
                let mut cyc = path[start..].to_vec();
                cyc.push(p.clone());
                return Some(cyc);
            }
            if done.contains(p) || !graph.nodes.contains_key(p) {
                continue;
            }
            visiting.insert(p.clone());
            path.push(p.clone());
            if let Some(cyc) = dfs(p, tech_id, proposed, graph, path, visiting, done) {
                return Some(cyc);
            }
            path.pop();
            visiting.remove(p);
        }
        done.insert(cur.to_owned());
        None
    }

    dfs(tech_id, tech_id, proposed_prereqs, graph, &mut path, &mut visiting, &mut done)
}

fn expand_line_deletion_span(text: &str, start: usize, end: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut ls = start;
    while ls > 0 && (bytes[ls - 1] == b' ' || bytes[ls - 1] == b'\t') {
        ls -= 1;
    }
    let at_line_start = ls == 0 || bytes[ls - 1] == b'\n';
    let mut after = end;
    while after < bytes.len() && (bytes[after] == b' ' || bytes[after] == b'\t') {
        after += 1;
    }
    if at_line_start && after + 1 < bytes.len() && bytes[after] == b'\r' && bytes[after + 1] == b'\n' {
        (ls, after + 2)
    } else if at_line_start && after < bytes.len() && bytes[after] == b'\n' {
        (ls, after + 1)
    } else if at_line_start && after == bytes.len() {
        (ls, after)
    } else {
        (start, end)
    }
}

fn detect_indent(text: &str, stmt_start: Option<usize>) -> &str {
    let Some(s) = stmt_start else { return "\t" };
    let line_start = text[..s].rfind('\n').map_or(0, |p| p + 1);
    let ws = &text[line_start..s];
    if !ws.is_empty() && ws.chars().all(|c| c == ' ' || c == '\t') {
        ws
    } else {
        "\t"
    }
}

fn has_complex_prereqs_block(raw_script: &str) -> bool {
    let Ok(parsed) = script::parse(raw_script) else {
        return false;
    };
    let Some(body) = parsed.iter().find_map(|e| match e {
        Entry::Assign {
            key, value: Value::Block(b), ..
        } if !key.starts_with('@') => Some(b.as_slice()),
        _ => None,
    }) else {
        return false;
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut complex = false;
    for stmt in body {
        if let Entry::Assign { key, value, .. } = stmt
            && key.eq_ignore_ascii_case("prerequisites")
        {
            extract_prereqs(value, &mut out, &mut seen, &mut complex);
        }
    }
    complex
}

/// Surgically updates `tier` and/or `prerequisites` at depth 1 inside a tech
/// block using [`script::tokenize_spans`], preserving comments, formatting, and
/// unrelated fields verbatim. Refuses prerequisite edits when the block uses
/// complex nested logic (`OR`/`AND`/`NOR`/`NOT`).
pub fn rewrite_tech_block(raw_script: &str, new_tier: Option<u32>, new_prereqs: Option<&[String]>) -> Result<String, String> {
    if new_tier.is_none() && new_prereqs.is_none() {
        return Ok(raw_script.to_owned());
    }
    if new_prereqs.is_some() && has_complex_prereqs_block(raw_script) {
        return Err("Refusing to rewrite prerequisites with nested logic operators.".to_owned());
    }
    let tokens = script::tokenize_spans(raw_script).map_err(|e| format!("Malformed tech script: {e}"))?;
    let Some(open_idx) = tokens.iter().position(|t| t.kind == TokenKind::Open) else {
        return Err("Tech script does not contain an object block.".to_owned());
    };
    let close_idx = script::find_matching_close(&tokens, open_idx).ok_or_else(|| "Unbalanced braces in tech script.".to_owned())?;

    let mut tier_spans: Vec<(usize, usize)> = Vec::new();
    let mut prereq_spans: Vec<(usize, usize)> = Vec::new();
    let mut first_stmt_start: Option<usize> = None;

    let mut i = open_idx + 1;
    while i < close_idx {
        let tok = &tokens[i];
        if tok.kind == TokenKind::Open {
            let sub_end = script::find_matching_close(&tokens, i).ok_or_else(|| "Unbalanced braces in tech script.".to_owned())?;
            i = sub_end + 1;
            continue;
        }
        if matches!(tok.kind, TokenKind::Atom | TokenKind::Quoted) && i + 2 < close_idx && matches!(tokens[i + 1].kind, TokenKind::Op(_)) {
            if first_stmt_start.is_none() {
                first_stmt_start = Some(tok.start);
            }
            let key = tok.value.as_str();
            let op = tokens[i + 1].value.as_str();
            let val = &tokens[i + 2];
            let (stmt_end, next_i) = if val.kind == TokenKind::Open {
                let sub_end = script::find_matching_close(&tokens, i + 2).ok_or_else(|| "Unbalanced braces in tech script.".to_owned())?;
                (tokens[sub_end.min(close_idx - 1)].end, sub_end + 1)
            } else {
                (val.end, i + 3)
            };
            if op == "=" {
                if key.eq_ignore_ascii_case("tier") {
                    tier_spans.push((tok.start, stmt_end));
                } else if key.eq_ignore_ascii_case("prerequisites") {
                    prereq_spans.push((tok.start, stmt_end));
                }
            }
            i = next_i;
            continue;
        }
        i += 1;
    }

    let indent = detect_indent(raw_script, first_stmt_start);
    let nl = if raw_script.contains("\r\n") { "\r\n" } else { "\n" };
    let open_end = tokens[open_idx].end;
    let (insert_pos, insert_prefix) = match raw_script[open_end..].find('\n') {
        Some(rel) => (open_end + rel + 1, ""),
        None => (open_end, nl),
    };

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    if let Some(t) = new_tier {
        let tier_line = format!("tier = {t}");
        if let Some(&(s, e)) = tier_spans.first() {
            edits.push((s, e, tier_line));
            for &(es, ee) in &tier_spans[1..] {
                let (ds, de) = expand_line_deletion_span(raw_script, es, ee);
                edits.push((ds, de, String::new()));
            }
        } else {
            edits.push((insert_pos, insert_pos, format!("{insert_prefix}{indent}{tier_line}{nl}")));
        }
    }

    if let Some(prereqs) = new_prereqs {
        if prereqs.is_empty() {
            for &(ps, pe) in &prereq_spans {
                let (ds, de) = expand_line_deletion_span(raw_script, ps, pe);
                edits.push((ds, de, String::new()));
            }
        } else {
            let quoted = prereqs.iter().map(|p| format!("\"{p}\"")).collect::<Vec<_>>().join(" ");
            let line = format!("prerequisites = {{ {quoted} }}");
            if let Some(&(s, e)) = prereq_spans.first() {
                edits.push((s, e, line));
                for &(es, ee) in &prereq_spans[1..] {
                    let (ds, de) = expand_line_deletion_span(raw_script, es, ee);
                    edits.push((ds, de, String::new()));
                }
            } else {
                edits.push((insert_pos, insert_pos, format!("{insert_prefix}{indent}{line}{nl}")));
            }
        }
    }

    edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut result = raw_script.to_owned();
    for (s, e, rep) in edits {
        result.replace_range(s..e, &rep);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tech_entry(id: &str, raw: &str) -> CatalogEntry {
        CatalogEntry {
            id: id.to_owned(),
            category: "technology".to_owned(),
            folder: "common/technology".to_owned(),
            display_name: id.to_owned(),
            description: String::new(),
            winner_mod: "Vanilla".to_owned(),
            winner_file: "common/technology/00_t.txt".to_owned(),
            is_vanilla: true,
            overridden_by: Vec::new(),
            summary_fields: Vec::new(),
            raw_script: raw.to_owned(),
            source_files: vec![("Vanilla".to_owned(), "common/technology/00_t.txt".to_owned())],
        }
    }

    #[test]
    fn builds_graph_detects_cycles_and_subgraphs() {
        let entries = vec![
            tech_entry("tech_a", "tech_a = { area = physics tier = 0 cost = 500 }"),
            tech_entry(
                "tech_b",
                "tech_b = { area = physics tier = 1 cost = 1000 prerequisites = { \"tech_a\" } is_rare = yes }",
            ),
            tech_entry("tech_c", "tech_c = { area = physics tier = 2 cost = 2000 prerequisites = { \"tech_b\" } }"),
        ];
        let graph = build_tech_graph(&entries, &LocaMap::default(), &HashMap::new());
        assert_eq!(graph.max_tier, 2);
        assert!(graph.nodes["tech_b"].is_rare);
        assert_eq!(graph.children["tech_a"], vec!["tech_b"]);
        assert_eq!(get_tech_subgraph(&graph, "tech_b", 1), vec!["tech_a", "tech_b", "tech_c"]);

        let cyc = detect_cycle(&graph, "tech_a", &["tech_c".to_owned()]);
        assert!(cyc.is_some(), "tech_a -> tech_c -> tech_b -> tech_a must cycle");
        assert!(detect_cycle(&graph, "tech_c", &["tech_a".to_owned()]).is_none());
    }

    #[test]
    fn rewrites_tech_preserving_comments_and_rejects_complex_prereqs() {
        let raw = "tech_x = {\n\t# keep comment\n\tarea = physics\n\ttier = 1\n\tprerequisites = { \"tech_a\" }\n\tweight = 100\n}\n";
        let out = rewrite_tech_block(raw, Some(2), Some(&["tech_b".to_owned(), "tech_c".to_owned()])).unwrap();
        assert!(out.contains("# keep comment"));
        assert!(out.contains("tier = 2"));
        assert!(out.contains("prerequisites = { \"tech_b\" \"tech_c\" }"));
        assert!(out.contains("weight = 100"));

        let complex = "tech_y = {\n\ttier = 1\n\tprerequisites = { OR = { tech_a tech_b } }\n}\n";
        assert!(rewrite_tech_block(complex, None, Some(&["tech_c".to_owned()])).is_err());
        assert!(rewrite_tech_block(complex, Some(2), None).is_ok());

        // Intentional rewrite must pass validate_object_since with empty sources slice.
        let checked = crate::merge::validate::validate_object_since("common/technology", "tech_x", &out, None, &[], &[], None);
        assert!(checked.is_ok(), "{:?}", checked.problems);
    }
}
