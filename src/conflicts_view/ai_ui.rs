use super::*;

#[derive(Debug, Clone)]
pub(super) enum Ai {
    Running,
    /// The model's notes on what it combined.
    Notes(String),
    /// Validation rejected the answer; the draft is kept for review and
    /// goes into the editable merge only after the player confirms it.
    Rejected {
        script: String,
        notes: String,
        scripts: Vec<ai::MergedScript>,
        rejection: Rejection,
    },
    /// The player chose to use a rejected draft anyway.
    Overridden {
        problem: String,
    },
    Failed(String),
}

/// What a run has streamed back so far, and how to stop it. Kept apart
/// from [`Ai`] so the reasoning stays readable after the answer arrives.
#[derive(Debug, Clone, Default)]
pub(super) struct AiProgress {
    pub(super) thinking: String,
    pub(super) output: String,
    pub(super) expanded: bool,
    pub(super) cancel: Option<ai::CancelToken>,
    pub(super) stopping: bool,
    /// Bumped when a selection or a new run makes an in-flight stream stale.
    pub(super) run: u64,
    /// The reader scrolled up from the end, so new text mustn't pull the
    /// view down.
    pub(super) detached: bool,
}

/// Longest thought the collapsed header previews.
pub(super) const HEADER_CHARS: usize = 160;

/// Cut `text` to at most `max` characters, ending in an ellipsis when cut.
pub(super) fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.to_owned(),
    }
}

/// Cut `text` to its last `max` characters, starting with an ellipsis when cut.
pub(super) fn truncate_start(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let keep = max.saturating_sub(1);
    format!("…{}", text.chars().skip(count - keep).collect::<String>())
}

pub(super) const PANE_GAP: f32 = 12.0;
/// The narrowest a mod's pane gets before the mod panes scroll sideways.
pub(super) const MOD_PANE_MIN: f32 = 320.0;
/// The narrowest the merge draft gets once the mod panes start to scroll.
pub(super) const DRAFT_PANE_MIN: f32 = 420.0;
pub(super) const BAR_HEIGHT: f32 = 40.0;
pub(super) const PREVIEW_ROW: f32 = 16.0;
/// More mods than this and "Keep …" becomes one dropdown instead of a button each.
pub(super) const KEEP_BUTTONS_MAX: usize = 4;

#[derive(Clone, PartialEq)]
pub(super) struct KeepChoice {
    pub(super) index: usize,
    pub(super) label: String,
}

impl std::fmt::Display for KeepChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

/// The model's JSON answer with its string escapes shown as they read. Only
/// for display: a trailing lone backslash (an escape cut mid-stream) and
/// unknown escapes are kept as they are.
pub(super) fn readable_answer(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.clone().next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(_) => {
                out.push('\\');
                continue;
            }
            None => {
                out.push('\\');
                continue;
            }
        }
        chars.next();
    }
    out
}

impl AiProgress {
    /// Fold a streamed piece in. Thinking after an answer means the model
    /// was asked to retry, so the rejected answer is dropped.
    pub(super) fn push(&mut self, progress: ai::Progress) {
        match progress {
            ai::Progress::Thinking(text) => {
                if !self.output.is_empty() {
                    self.output.clear();
                }
                self.thinking.push_str(&text);
            }
            ai::Progress::Output(text) => self.output.push_str(&text),
        }
    }

    pub(super) fn words(&self) -> usize {
        self.thinking.split_whitespace().count()
    }

    /// The latest non-empty line, for the collapsed header.
    pub(super) fn latest(&self) -> String {
        self.thinking
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| truncate_chars(line, HEADER_CHARS))
            .unwrap_or_default()
    }
}

/// One key into the pane's cached diff data. The merge text is part of the

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiDraft {
    pub script: String,
    pub notes: String,
    /// Merged inline scripts that replace base game ones, saved with the object.
    pub scripts: Vec<ai::MergedScript>,
    pub problem: Option<Rejection>,
}

/// Why validation rejected a draft: a one-line summary for the banner and
/// the full list for the collapsible details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// Additions dropped from each mod, as (mod, count).
    pub(super) dropped: Vec<(String, usize)>,
    /// The first problem as one short line; the summary when `dropped` is empty.
    pub(super) first: String,
    /// Errors besides the dropped additions.
    pub(super) others: usize,
    pub(super) details: String,
}

impl Rejection {
    pub(super) fn from_checked(checked: &ai::Checked, summary: &str) -> Self {
        use drukhal_core::merge::validate::{ProblemKind, Severity};
        let mut dropped: Vec<(String, usize)> = Vec::new();
        let mut details: Vec<String> = Vec::new();
        let mut first = None;
        let mut others = 0;
        for problem in &checked.problems {
            let missing = match (&problem.kind, &problem.source_label) {
                (ProblemKind::DroppedAddition, Some(label)) => parse_missing(&problem.message, label),
                _ => None,
            };
            match missing {
                Some((items, count)) => {
                    match dropped.iter_mut().find(|(name, _)| *name == problem.source_label.clone().unwrap_or_default()) {
                        Some((_, total)) => *total += count,
                        None => dropped.push((problem.source_label.clone().unwrap_or_default(), count)),
                    }
                    details.push(missing_details(problem.source_label.as_deref().unwrap_or_default(), &items, count));
                }
                None => {
                    if problem.severity == Severity::Error {
                        others += 1;
                        if first.is_none() {
                            first = Some(problem.message.clone());
                        }
                    }
                    details.push(problem.message.clone());
                }
            }
        }
        if details.is_empty() {
            details.push(summary.to_owned());
        }
        let first = first.unwrap_or_else(|| summary.to_owned());
        let first = first.lines().next().unwrap_or_default().to_owned();
        Self {
            dropped,
            first: truncate_chars(&first, HEADER_CHARS),
            others,
            details: details.join("\n\n"),
        }
    }

    /// "12 changes from A, 1 change from B", when additions were dropped.
    pub(super) fn dropped_text(&self) -> Option<String> {
        if self.dropped.is_empty() {
            return None;
        }
        let parts: Vec<String> = self
            .dropped
            .iter()
            .map(|(name, count)| {
                tnf!(
                    "{count} change from {name}",
                    "{count} changes from {name}",
                    count = *count,
                    name = name.as_str()
                )
            })
            .collect();
        Some(parts.join(", "))
    }

    /// "2 other problems": the errors besides the dropped additions, so the
    /// one-line summary doesn't leave them to the details.
    pub(super) fn others_text(&self) -> Option<String> {
        (self.others > 0).then(|| tnf!("{count} other problem", "{count} other problems", count = self.others))
    }

    /// What the player is told when they use the draft anyway.
    pub(super) fn reason(&self) -> String {
        match (self.dropped_text(), self.others_text()) {
            (Some(text), Some(others)) => tf!("it left out {changes} and has {others}", changes = text.as_str(), others = others.as_str()),
            (Some(text), None) => tf!("it left out {changes}", changes = text.as_str()),
            (None, _) => self.first.clone(),
        }
    }
}

/// The sampled items and the total count from a "Missing additions from
/// {name}: a, b (+N more)" message.
pub(super) fn parse_missing(message: &str, name: &str) -> Option<(Vec<String>, usize)> {
    let marker = format!("{name}: ");
    let rest = &message[message.find(&marker)? + marker.len()..];
    let (list, more) = match rest.rfind(" (+") {
        Some(at) => {
            let tail = &rest[at + 3..];
            let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
            (&rest[..at], digits.parse::<usize>().ok()?)
        }
        None => (rest, 0),
    };
    let items: Vec<String> = list.split(", ").filter(|item| !item.is_empty()).map(str::to_owned).collect();
    if items.is_empty() {
        return None;
    }
    let count = items.len() + more;
    Some((items, count))
}

/// One mod's dropped additions, one per line, without the leading object
/// folder they all share.
pub(super) fn missing_details(name: &str, items: &[String], count: usize) -> String {
    let first = items[0].split_once('/').map(|(head, _)| head);
    let shared = first.filter(|head| items.iter().all(|item| item.strip_prefix(head).is_some_and(|rest| rest.starts_with('/'))));
    let mut lines = Vec::new();
    lines.push(match shared {
        Some(head) => tf!("Missing from {name}, under {prefix}/:", name = name, prefix = head),
        None => tf!("Missing from {name}:", name = name),
    });
    for item in items {
        let item = shared.and_then(|head| item.strip_prefix(head)).map_or(item.as_str(), |rest| &rest[1..]);
        lines.push(format!("  {item}"));
    }
    if count > items.len() {
        lines.push(tnf!("  and {count} more", "  and {count} more", count = count - items.len()));
    }
    lines.join("\n")
}

/// Keeps the model's answer when validation rejected it, so the player can
/// review it or use it deliberately. The structured problems are added
/// when the summary doesn't already say them.
pub(super) fn ai_draft(checked: ai::Checked) -> AiDraft {
    let problem = match &checked.script {
        Ok(_) => None,
        Err(summary) => Some(Rejection::from_checked(&checked, summary)),
    };
    let script = checked.script.unwrap_or(checked.merged.script);
    AiDraft {
        script,
        notes: checked.merged.notes,
        scripts: checked.scripts,
        problem,
    }
}
