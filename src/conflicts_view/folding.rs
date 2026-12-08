//! A read-only pane with its unchanged runs of lines folded away, each run
//! standing as one marker line. The pane's buffer holds the folded text, so
//! this maps lines between it and the version's own lines.

use std::ops::Range;

/// Lines of a run left showing next to a change.
const CONTEXT: usize = 3;
/// Runs shorter than this, after the context, stay open.
const MIN: usize = 4;

/// The runs of lines to fold away, given which lines changed. The start and
/// end of the text have no change to give context to. Nothing folds when
/// nothing changed.
pub fn runs(changed: &[bool]) -> Vec<Range<usize>> {
    if !changed.contains(&true) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut at = 0;
    while at < changed.len() {
        if changed[at] {
            at += 1;
            continue;
        }
        let end = changed[at..].iter().position(|&c| c).map_or(changed.len(), |p| at + p);
        let from = if at == 0 { 0 } else { at + CONTEXT };
        let to = if end == changed.len() { end } else { end.saturating_sub(CONTEXT) };
        if to > from && to - from >= MIN {
            out.push(from..to);
        }
        at = end;
    }
    out
}

/// The runs a pane has folded, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folding {
    runs: Vec<Range<usize>>,
}

impl Folding {
    pub fn new(runs: Vec<Range<usize>>) -> Self {
        Self { runs }
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// The folded text of `lines`, `marker` giving the line for a run of that many lines.
    pub fn text(&self, lines: &[String], marker: impl Fn(usize) -> String) -> String {
        let mut shown: Vec<String> = Vec::with_capacity(lines.len());
        let mut runs = self.runs.iter().peekable();
        let mut at = 0;
        while at < lines.len() {
            match runs.peek() {
                Some(run) if run.start == at => {
                    shown.push(marker(run.len()));
                    at = run.end;
                    runs.next();
                }
                _ => {
                    shown.push(lines[at].clone());
                    at += 1;
                }
            }
        }
        shown.join("\n")
    }

    /// The line showing version line `line`: the marker's, inside a run.
    pub fn to_shown(&self, line: usize) -> usize {
        let mut hidden = 0;
        for run in &self.runs {
            if line < run.start {
                break;
            }
            if line < run.end {
                return run.start - hidden;
            }
            hidden += run.len() - 1;
        }
        line - hidden
    }

    /// The version line shown on `line`: a marker stands for the start of its run.
    pub fn to_line(&self, shown: usize) -> usize {
        let mut hidden = 0;
        for run in &self.runs {
            let marker = run.start - hidden;
            if shown < marker {
                break;
            }
            if shown == marker {
                return run.start;
            }
            hidden += run.len() - 1;
        }
        shown + hidden
    }

    /// The run a marker on `shown` stands for.
    pub fn run_at(&self, shown: usize) -> Option<Range<usize>> {
        let mut hidden = 0;
        for run in &self.runs {
            if shown == run.start - hidden {
                return Some(run.clone());
            }
            hidden += run.len() - 1;
        }
        None
    }

    /// One value per shown line: the version line's own, `fold` for a marker.
    pub fn per_shown<T: Clone>(&self, per_line: &[T], fold: T) -> Vec<T> {
        let mut out = Vec::with_capacity(per_line.len());
        let mut runs = self.runs.iter().peekable();
        let mut at = 0;
        while at < per_line.len() {
            match runs.peek() {
                Some(run) if run.start == at => {
                    out.push(fold.clone());
                    at = run.end;
                    runs.next();
                }
                _ => {
                    out.push(per_line[at].clone());
                    at += 1;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed_at(len: usize, lines: &[usize]) -> Vec<bool> {
        (0..len).map(|l| lines.contains(&l)).collect()
    }

    #[test]
    fn a_long_unchanged_run_folds_but_for_the_lines_around_the_changes() {
        let changed = changed_at(30, &[10, 20]);

        assert_eq!(runs(&changed), vec![0..7, 24..30]);
    }

    #[test]
    fn short_runs_and_texts_without_changes_stay_open() {
        assert_eq!(runs(&changed_at(30, &[10, 15])), vec![0..7, 19..30]);
        assert_eq!(runs(&changed_at(30, &[])), Vec::<Range<usize>>::new());
    }

    #[test]
    fn lines_map_between_the_version_and_the_folded_view() {
        let folding = Folding::new(vec![2..8, 10..15]);

        assert_eq!(folding.to_shown(1), 1);
        assert_eq!(folding.to_shown(2), 2, "the run's marker");
        assert_eq!(folding.to_shown(5), 2, "inside the run");
        assert_eq!(folding.to_shown(8), 3);
        assert_eq!(folding.to_shown(10), 5, "the second run's marker");
        assert_eq!(folding.to_shown(15), 6);
        assert_eq!(folding.to_line(1), 1);
        assert_eq!(folding.to_line(2), 2, "a marker stands for its run's first line");
        assert_eq!(folding.to_line(3), 8);
        assert_eq!(folding.to_line(5), 10);
        assert_eq!(folding.to_line(6), 15);
    }

    #[test]
    fn the_folded_text_has_one_marker_per_run() {
        let lines: Vec<String> = ["a", "b", "c", "d", "e", "f"].iter().map(|s| s.to_string()).collect();
        let folding = Folding::new(std::iter::once(1..4).collect());

        assert_eq!(folding.text(&lines, |count| format!("<{count}>")), "a\n<3>\ne\nf");
        assert_eq!(folding.run_at(1), Some(1..4));
        assert_eq!(folding.run_at(2), None);
        assert_eq!(folding.per_shown(&[1, 2, 3, 4, 5, 6], 0), vec![1, 0, 5, 6]);
    }
}
