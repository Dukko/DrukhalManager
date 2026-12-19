use super::*;

#[test]
fn the_message_after_the_last_wraps_to_the_first() {
    assert_eq!(next_meme(0, 16), 1);
    assert_eq!(next_meme(15, 16), 0);
}

#[test]
fn the_starting_message_follows_the_clock_within_the_list() {
    assert_eq!(start_meme(35, 16), 3);
    assert_eq!(start_meme(u64::MAX, 16), 15);
}

#[test]
fn every_message_is_filled_in() {
    assert!(memes().iter().all(|m| !m.is_empty()));
}

#[test]
fn the_celebration_shows_only_when_conflicts_exist_and_all_are_done_and_none_is_opened_by_hand() {
    assert!(celebrates(124, 124, false));
    assert!(!celebrates(124, 123, false));
    assert!(!celebrates(0, 0, false), "no conflicts at all keeps the plain placeholder");
    assert!(!celebrates(124, 124, true), "a done conflict the player opened shows its panes");
}

#[test]
fn a_new_attempt_replaces_the_rejected_answer() {
    let mut progress = AiProgress::default();
    progress.push(ai::Progress::Thinking("first".into()));
    progress.push(ai::Progress::Output("{\"bad\":1}".into()));
    progress.push(ai::Progress::Thinking("\n\nrejected\n\n".into()));
    progress.push(ai::Progress::Output("{\"ok\":2}".into()));
    assert_eq!(progress.output, "{\"ok\":2}");
    assert_eq!(progress.thinking, "first\n\nrejected\n\n");
}

#[test]
fn answer_escapes_read_naturally() {
    assert_eq!(readable_answer(r#"{"notes": "a\nb\t\"c\" \\d"}"#), "{\"notes\": \"a\nb\t\"c\" \\d\"}");
    assert_eq!(readable_answer(r"\\n"), "\\n", "an escaped backslash is not a newline");
    assert_eq!(readable_answer(r"cut\"), "cut\\", "a half-streamed escape is left alone");
    assert_eq!(readable_answer(r"\u00e9"), "\\u00e9");
}

#[test]
fn header_preview_is_one_short_line() {
    assert_eq!(truncate_chars("short", 160), "short");
    assert_eq!(truncate_chars("héllo wörld", 5), "héllo…");
    let progress = AiProgress {
        thinking: format!("first\n{}\n", "é".repeat(500)),
        ..AiProgress::default()
    };
    assert_eq!(progress.latest().chars().count(), HEADER_CHARS + 1);
}

#[test]
fn finds_changed_added_and_removed_blocks() {
    let src = ["a", "b", "x", "c", "y", "z"];
    let dst = ["a", "b", "c", "w", "d"];
    assert_eq!(hunks(&src, &dst, false), vec![Hunk { src: 2..3, dst: 2..2 }, Hunk { src: 4..6, dst: 3..5 }]);
    assert_eq!(hunks(&["a"], &["a"], false), vec![]);
}

#[test]
fn take_change_copies_one_hunk_from_the_other_version() {
    let merge = "a\nb\nc\n";
    let other = "a\nB\nc\n";
    assert_eq!(take_change(merge, other, 0, false).as_deref(), Some("a\nB\nc\n"));
    assert_eq!(take_change(merge, merge, 0, false), None, "no hunk when they agree");
    // With two hunks, only the picked one is copied across.
    let other = "A\nb\nC\n";
    assert_eq!(take_change(merge, other, 0, false).as_deref(), Some("A\nb\nc\n"));
    assert_eq!(take_change(merge, other, 1, false).as_deref(), Some("a\nb\nC\n"));
    assert_eq!(take_change(merge, other, 2, false), None);
}

#[test]
fn spacing_only_changes_are_differences_until_ignore_spacing_is_on() {
    let merge = "a = {\n\tb = 1\n}\n";
    let other = "a = {\n    b  =  1\n}\n";

    assert_eq!(
        hunks(&other.lines().collect::<Vec<_>>(), &merge.lines().collect::<Vec<_>>(), false),
        vec![Hunk { src: 1..2, dst: 1..2 }]
    );
    assert_eq!(hunks(&other.lines().collect::<Vec<_>>(), &merge.lines().collect::<Vec<_>>(), true), vec![]);
    assert_eq!(line_diff(merge, other, false).hunks.len(), 1);
    assert_eq!(line_diff(merge, other, true).hunks.len(), 0);
    assert_eq!(take_change(merge, other, 0, false).as_deref(), Some("a = {\n    b  =  1\n}\n"));
    assert_eq!(take_change(merge, other, 0, true), None, "nothing to take when only spacing differs");
}

#[test]
fn a_version_ending_in_an_extra_blank_line_differs_in_both_finders_and_can_be_taken() {
    let merge = "a\nb";
    let other = "a\nb\n\n";

    assert_eq!(hunks(&other.lines().collect::<Vec<_>>(), &merge.lines().collect::<Vec<_>>(), false).len(), 1);
    assert_eq!(line_diff(merge, other, false).hunks.len(), 1, "the blank line is a difference here too");
    assert_eq!(take_change(merge, other, 0, false).as_deref(), Some("a\nb\n"));
}

#[test]
fn selecting_across_a_fold_takes_the_hidden_lines_not_the_marker() {
    let mut state = long_state();
    state.fold = true;
    state.refresh_folds();
    let at = |line, column| text_editor::Position { line, column };

    state.source_editors[0].move_to(text_editor::Cursor {
        position: at(2, 4),
        selection: Some(at(0, 0)),
    });
    let text = state.selected_text(0).unwrap();

    assert!(!text.contains('⋯'), "{text}");
    assert!(text.starts_with("line 0\nline 1\n") && text.ends_with("line 47\nline"), "{text}");
    assert_eq!(text.lines().count(), 49);
}

#[test]
fn copy_over_from_a_selection_across_a_fold_puts_real_lines_in_the_merge() {
    let mut state = long_state();
    state.fold = true;
    state.refresh_folds();
    state.last_pane = Some(0);
    let at = |line, column| text_editor::Position { line, column };

    state.source_editors[0].move_to(text_editor::Cursor {
        position: at(1, 7),
        selection: Some(at(0, 0)),
    });
    state.copy_over();

    let merged = state.merge_editor.text();
    assert!(!merged.contains('⋯'));
    assert!(merged.starts_with("line 0\nline 1\n"), "{merged}");
}

#[test]
fn trailing_spaces_never_count_as_a_difference() {
    assert_eq!(hunks(&["a  ", "b"], &["a", "b\t"], false), vec![]);
    assert_eq!(line_diff("a\nb", "a  \nb\t", false).hunks.len(), 0);
}

#[test]
fn blocks_are_whole_objects() {
    let theirs = ["x = {", "\tcost = 300", "\tgpm = {", "\t\ta = 1", "\t}", "}"];
    let ours = ["x = {", "\tcost = 250", "\tecc = {", "\t\tb = 2", "\t}", "}"];
    let h = hunks(&theirs, &ours, false);
    // The `gpm` block takes its own closing brace with it.
    assert!(h.iter().any(|h| h.src.contains(&2) && h.src.contains(&4)), "{h:?}");
}

#[test]
fn scroll_sync_passes_an_offset_to_the_other_panes() {
    let mut sync = ScrollSync::default();
    assert_eq!(sync.sync(1, 120.0, 3), vec![0, 2]);
    // The panes just scrolled report the same offset back: no echo loop.
    assert_eq!(sync.sync(0, 120.0, 3), Vec::<usize>::new());
    assert_eq!(sync.sync(2, 120.4, 3), Vec::<usize>::new());
    // Scrolling another pane at a new offset takes ownership of the sync.
    assert_eq!(sync.sync(2, 240.0, 3), vec![0, 1]);
    assert_eq!(sync.sync(1, 240.0, 3), Vec::<usize>::new());
    sync.reset();
    assert_eq!(sync.sync(0, 240.0, 3), vec![1, 2]);
}

#[test]
fn scroll_sync_ignores_offsets_that_cannot_be_used() {
    let mut sync = ScrollSync::default();
    assert_eq!(sync.sync(0, f32::NAN, 2), Vec::<usize>::new());
    assert_eq!(sync.sync(0, f32::INFINITY, 2), Vec::<usize>::new());
    assert_eq!(sync.sync(0, 12.0, 2), vec![1]);
    assert_eq!(sync.sync(1, 12.2, 2), Vec::<usize>::new());
}

#[test]
fn a_few_mods_share_the_width_without_scrolling() {
    let layout = pane_layout(1550.0, 2, false);

    assert!(!layout.scroll);
    assert!(layout.mod_px >= MOD_PANE_MIN);
}

#[test]
fn many_mods_scroll_while_the_draft_keeps_a_fixed_width() {
    let layout = pane_layout(1550.0, 9, false);

    assert!(layout.scroll);
    assert_eq!(layout.mod_width, Length::Fixed(320.0));
    assert_eq!(layout.draft, Length::Fixed(620.0));
}

#[test]
fn a_narrow_window_still_gives_the_draft_its_minimum() {
    let layout = pane_layout(900.0, 4, false);

    assert_eq!(layout.draft, Length::Fixed(420.0));
}

#[test]
fn pane_ids_are_stable_and_distinct() {
    assert_eq!(pane_id(2), pane_id(2));
    assert_ne!(pane_id(0), pane_id(1));
}

fn checked(script: Result<String, String>) -> ai::Checked {
    ai::Checked {
        merged: ai::Merged {
            script: "kept = 1".into(),
            notes: "combined".into(),
            usage: None,
        },
        script,
        problems: Vec::new(),
        retried: false,
        scripts: Vec::new(),
    }
}

#[test]
fn ai_draft_keeps_a_rejected_answer_and_every_problem() {
    use drukhal_core::merge::validate::{Problem, ProblemKind, Severity};
    let mut answer = checked(Err("Missing additions from Mod B".into()));
    answer.problems.push(Problem {
        severity: Severity::Error,
        kind: ProblemKind::DroppedAddition,
        message: "Missing additions from Mod B: x".into(),
        source_label: Some("Mod B".into()),
    });
    let draft = ai_draft(answer);
    assert_eq!(draft.script, "kept = 1", "the rejected answer is still available");
    assert_eq!(draft.notes, "combined");
    let rejection = draft.problem.unwrap();
    assert_eq!(rejection.dropped, vec![("Mod B".to_owned(), 1)]);
    assert!(rejection.details.contains("Mod B"), "{}", rejection.details);
}

fn dropped(label: &str, message: &str) -> drukhal_core::merge::validate::Problem {
    use drukhal_core::merge::validate::{Problem, ProblemKind, Severity};
    Problem {
        severity: Severity::Error,
        kind: ProblemKind::DroppedAddition,
        message: message.into(),
        source_label: Some(label.into()),
    }
}

fn error(message: &str) -> drukhal_core::merge::validate::Problem {
    use drukhal_core::merge::validate::{Problem, ProblemKind, Severity};
    Problem {
        severity: Severity::Error,
        kind: ProblemKind::Syntax,
        message: message.into(),
        source_label: None,
    }
}

#[test]
fn rejection_counts_dropped_additions_per_mod() {
    let mut answer = checked(Err("Missing additions from A: long summary".into()));
    answer
        .problems
        .push(dropped("A", "Missing additions from A: t/x/a=yes, t/x/b=yes, t/y/c=yes, t/y/d=yes (+8 more)"));
    answer.problems.push(dropped("B", "Missing additions from B: other/z=1"));
    let rejection = ai_draft(answer).problem.unwrap();
    assert_eq!(rejection.dropped, vec![("A".to_owned(), 12), ("B".to_owned(), 1)]);
    assert_eq!(rejection.dropped_text().unwrap(), "12 changes from A, 1 change from B");
    assert_eq!(
        rejection.details,
        "Missing from A, under t/:\n  x/a=yes\n  x/b=yes\n  y/c=yes\n  y/d=yes\n  and 8 more\n\nMissing from B, under other/:\n  z=1"
    );
}

#[test]
fn rejection_without_dropped_additions_shows_one_truncated_line() {
    let long = format!("Bad token {}\nsecond line", "x".repeat(400));
    let mut answer = checked(Err("summary".into()));
    answer.problems.push(drukhal_core::merge::validate::Problem {
        severity: drukhal_core::merge::validate::Severity::Error,
        kind: drukhal_core::merge::validate::ProblemKind::DroppedAddition,
        message: long,
        source_label: None,
    });
    let rejection = ai_draft(answer).problem.unwrap();
    assert!(rejection.dropped.is_empty());
    assert_eq!(rejection.first.chars().count(), HEADER_CHARS + 1);
    assert!(!rejection.first.contains('\n'));
}

#[test]
fn ai_draft_accepts_a_valid_answer() {
    let draft = ai_draft(checked(Ok("clean = 1".into())));
    assert_eq!(draft.script, "clean = 1");
    assert_eq!(draft.notes, "combined");
    assert_eq!(draft.problem, None);
}

#[test]
fn editing_keeps_blank_lines_and_drops_only_the_last_newline() {
    assert_eq!(edited_merge_lines("a\n\nb\n"), vec!["a", "", "b"]);
    assert_eq!(edited_merge_lines("a\n\nb"), vec!["a", "", "b"]);
    assert!(edited_merge_lines("").is_empty());
}

#[test]
fn line_tints_follow_the_cached_diff_flags() {
    let data = PaneData {
        lines: vec!["a".into(), "b".into(), "c".into(), "d".into()],
        differs: vec![false, true, false, false],
        from_base: vec![false, false, true, true],
        shared: vec![false, false, false, true],
        diff: Diff {
            rows: Vec::new(),
            hunks: vec![diff::Hunk {
                rows: 0..1,
                left: 0..0,
                right: 3..4,
            }],
        },
        ..PaneData::default()
    };
    assert_eq!(
        line_tints(&data, false, 3..4),
        vec![LineTint::Plain, LineTint::Differs, LineTint::Plain, LineTint::Change]
    );
    assert_eq!(
        line_tints(&data, true, 3..4),
        vec![LineTint::Plain, LineTint::Plain, LineTint::FromBase, LineTint::Change]
    );
    let base = data.clone();
    assert_eq!(
        line_tints(&base, true, 0..0),
        vec![LineTint::Plain, LineTint::Plain, LineTint::FromBase, LineTint::Shared]
    );
    assert_eq!(line_tints(&base, false, 0..0)[1], LineTint::Differs);
}

#[test]
fn block_at_line_finds_the_clicked_or_nearest_block() {
    let data = PaneData {
        lines: vec!["a".into(), "b".into(), "c".into()],
        block: vec![Some(Block { version: 1, hunk: 0 }), None, Some(Block { version: 1, hunk: 1 })],
        ..PaneData::default()
    };
    assert_eq!(block_at_line(&data, 0), Some(Block { version: 1, hunk: 0 }));
    assert_eq!(block_at_line(&data, 1), Some(Block { version: 1, hunk: 0 }), "the block above wins a tie");
    assert_eq!(block_at_line(&data, 2), Some(Block { version: 1, hunk: 1 }));
    assert_eq!(block_at_line(&PaneData::default(), 2), None);
}

fn sample_versions() -> Versions {
    let source = |label: &str, text: &str| Source {
        label: label.into(),
        file: "f.txt".into(),
        text: text.into(),
    };
    Versions {
        item: Item::Object(0),
        vanilla: None,
        sources: vec![source("A", "a\nb\n"), source("B", "a\nx\n")],
        positions: vec![0, 1],
        prints: Vec::new(),
        missing: Vec::new(),
        winner: Some((0, conflicts::Reason::LastFile)),
        inline: Vec::new(),
    }
}

#[test]
fn every_source_stays_visible_and_the_merge_has_its_own_pane() {
    let versions = sample_versions(); // A (the winner) is on the left
    let merge = "a\nx";
    let draft_at = editable_version(&versions);
    assert_eq!(draft_at, 2, "the draft follows both source panes");

    let winner = compute_pane_data(&versions, 0, merge, Compare::Merge, false);
    assert_eq!(winner.lines, vec!["a", "b"], "the winning mod keeps its own pane");
    assert!(winner.block.iter().flatten().any(|b| *b == Block { version: 0, hunk: 0 }));
    assert!(winner.differs[1], "the changed line is highlighted");

    let other = compute_pane_data(&versions, 1, merge, Compare::Merge, false);
    assert_eq!(other.lines, vec!["a", "x"], "the other mod's real definition is not replaced by the draft");

    let draft = compute_pane_data(&versions, draft_at, merge, Compare::Merge, false);
    assert_eq!(draft.lines, vec!["a", "x"], "the dedicated pane edits the merge");
    assert!(draft.block.iter().all(Option::is_none), "it has no blocks of its own");
}

#[test]
fn scroll_lines_map_across_inserted_and_removed_blocks() {
    // The right text has two extra lines after "b"; the left one drops "d".
    let left = "a\nb\nc\nd\ne";
    let right = "a\nb\nx\ny\nc\ne";
    let rows = diff::lines(left, right, true).rows;
    assert_eq!(counterpart(&rows, true, 0), Some(0));
    assert_eq!(counterpart(&rows, true, 2), Some(4), "'c' sits two lines lower on the right");
    assert_eq!(counterpart(&rows, true, 4), Some(5), "lines after the blocks keep their offset");
    assert_eq!(counterpart(&rows, false, 4), Some(2), "and the other way round");
    assert_eq!(counterpart(&rows, false, 2), Some(2), "inside an added run it waits at the block start");
    assert_eq!(counterpart(&rows, true, 3), Some(5), "a line the right lacks maps to the next one it has");
    assert_eq!(counterpart(&rows, true, 9), None, "a line past the end has no partner");
}

#[test]
fn scroll_lines_map_past_a_trailing_block() {
    let rows = diff::lines("a\nb", "a\nb\nc\nd", true).rows;
    assert_eq!(counterpart(&rows, false, 3), Some(2), "added lines at the end map just past the last line");
}

#[test]
fn a_blank_line_only_one_version_has_is_a_difference() {
    let versions = two_versions("a = 1\n\nb = 2\n", "a = 1\nb = 2\n");
    let merge = "a = 1\nb = 2\n";
    let left = compute_pane_data(&versions, 0, merge, Compare::Merge, false);
    assert_eq!(left.differs, vec![false, true, false], "the extra blank line is tinted");
    assert_eq!(left.diff.hunks.len(), 1, "and counts as a difference");
}

/// A large Paradox-like file: `objects` blocks of ten lines each, with
/// every `every`th block edited so two versions differ in many places.
fn big_text(objects: usize, edit: impl Fn(usize) -> Option<&'static str>) -> String {
    let mut out = String::new();
    for k in 0..objects {
        out.push_str(&format!(
            "trait_{k} = {{\n\tcost = {k}\n\tpotential = {{\n\t\tNOT = {{ has_trait = x{k} }}\n\t}}\n"
        ));
        match edit(k) {
            Some(extra) => out.push_str(extra),
            None => out.push_str("\tweight = 1\n"),
        }
        out.push_str("\tmodifier = {\n\t\tpop_happiness = 0.1\n\t}\n}\n\n");
    }
    out
}

/// Timing of the work a redraw of a large conflict does. Run with
/// `cargo test --release timing_large_file -- --ignored --nocapture`.
#[test]
#[ignore = "timing probe, not a check"]
fn timing_large_file_view_work() {
    use std::time::Instant;
    let left = big_text(260, |k| (k % 4 == 0).then_some("\tweight = 2\n\textra = yes\n"));
    let right = big_text(260, |k| (k % 5 == 0).then_some("\n\tweight = 3\n"));
    let source = |label: &str, text: &str| Source {
        label: label.into(),
        file: "f.txt".into(),
        text: text.into(),
    };
    let versions = Versions {
        item: Item::Object(0),
        vanilla: None,
        sources: vec![source("Left", &left), source("Right", &right)],
        positions: vec![0, 1],
        prints: Vec::new(),
        missing: Vec::new(),
        winner: Some((1, conflicts::Reason::LastFile)),
        inline: Vec::new(),
    };
    let mut state = State::new();
    state.selected = Some(Item::Object(0));
    state.versions = Some(Arc::new(versions));
    let lines = state.merge_lines().len();
    let time = |what: &str, mut f: Box<dyn FnMut() + '_>| {
        let start = Instant::now();
        for _ in 0..10 {
            f();
        }
        println!("{what:<34} {:>9.3} ms", start.elapsed().as_secs_f64() * 100.0);
    };
    println!("lines: {lines}");
    let start = Instant::now();
    let first = state.pane_data_for(0);
    state.pane_data_for(1);
    state.pane_data_for(2);
    println!(
        "{:<34} {:>9.3} ms (hunks left {})",
        "cold pane data x3",
        start.elapsed().as_secs_f64() * 1000.0,
        first.diff.hunks.len()
    );
    time("merge_lines().join", Box::new(|| drop(state.merge_lines().join("\n"))));
    time("pane_data_for warm", Box::new(|| drop(state.pane_data_for(0))));
    time("blocks()", Box::new(|| drop(state.blocks())));
    time("changes()", Box::new(|| drop(state.changes())));
    let data = state.pane_data_for(0);
    time("line_tints", Box::new(|| drop(line_tints(&data, false, 0..0))));
    let start = Instant::now();
    state.change = Some(Change { version: 0, hunk: 3 });
    state.pane_data_for(0);
    state.pane_data_for(1);
    state.pane_data_for(2);
    println!("{:<34} {:>9.3} ms", "cold after step change x3", start.elapsed().as_secs_f64() * 1000.0);
}

const BLOCK_A: &str = "a = {\n\tx = 1\n}\n";
const BLOCK_B: &str = "b = {\n\ty = 2\n}\n";
const BLOCK_C: &str = "c = {\n\tif = {\n\t\tlimit = { z = 3 }\n\t}\n}\n";

fn two_versions(left: &str, right: &str) -> Versions {
    let source = |label: &str, text: &str| Source {
        label: label.into(),
        file: "f.txt".into(),
        text: text.into(),
    };
    Versions {
        item: Item::Object(0),
        vanilla: None,
        sources: vec![source("Left", left), source("Right", right)],
        positions: vec![0, 1],
        prints: Vec::new(),
        missing: Vec::new(),
        winner: Some((1, conflicts::Reason::LastFile)),
        inline: Vec::new(),
    }
}

fn flagged(data: &PaneData) -> Vec<&str> {
    data.lines.iter().zip(&data.differs).filter(|(_, d)| **d).map(|(l, _)| l.as_str()).collect()
}

#[test]
fn a_block_appended_verbatim_to_the_merge_clears_its_source_difference() {
    let left = format!("{BLOCK_A}{BLOCK_B}{BLOCK_C}");
    let versions = two_versions(&left, &format!("{BLOCK_A}{BLOCK_B}"));
    let merge = format!("{BLOCK_A}{BLOCK_B}{BLOCK_C}");

    let source_pane = compute_pane_data(&versions, 0, &merge, Compare::Merge, false);
    let other_pane = compute_pane_data(&versions, 1, &merge, Compare::Merge, false);
    let merge_pane = compute_pane_data(&versions, editable_version(&versions), &merge, Compare::Merge, false);

    assert_eq!(
        flagged(&source_pane),
        Vec::<&str>::new(),
        "the copied block no longer differs on its source pane"
    );
    assert!(source_pane.block.iter().all(Option::is_none), "and nothing is left to add from it");
    assert_eq!(flagged(&other_pane), Vec::<&str>::new(), "the other source still shows its own text");
    assert!(
        flagged(&merge_pane).contains(&"c = {"),
        "the draft remains different from the version that lacks the block"
    );
}

#[test]
fn a_crlf_source_matches_a_merge_edited_with_lf_endings() {
    let left = format!("{BLOCK_A}{BLOCK_C}").replace('\n', "\r\n");
    let versions = two_versions(&left, BLOCK_A);
    let merge = format!("{BLOCK_A}{BLOCK_C}");

    let source_pane = compute_pane_data(&versions, 0, &merge, Compare::Merge, false);

    assert_eq!(flagged(&source_pane), Vec::<&str>::new());
}

#[test]
fn a_block_pasted_before_the_previous_closing_brace_is_flagged_on_both_sides() {
    let left = format!("{BLOCK_A}{BLOCK_B}{BLOCK_C}");
    let versions = two_versions(&left, &format!("{BLOCK_A}{BLOCK_B}"));
    let merge = format!("{BLOCK_A}b = {{\n\ty = 2\n{BLOCK_C}}}\n");

    let source_pane = compute_pane_data(&versions, 0, &merge, Compare::Merge, false);
    let merge_pane = compute_pane_data(&versions, editable_version(&versions), &merge, Compare::Merge, false);

    assert!(flagged(&source_pane).contains(&"c = {"), "{:?}", flagged(&source_pane));
    assert!(flagged(&merge_pane).contains(&"c = {"), "{:?}", flagged(&merge_pane));
}

#[test]
fn copying_from_the_editor_keeps_tabs_and_crlf_sources_become_the_same_lines() {
    let source = "a = {\r\n\tx = 1\r\n\t\ty = 2\r\n}\r\n";
    let mut content = code_editor::Content::<iced::Renderer>::with_text(source);
    content.perform(text_editor::Action::SelectAll);

    let copied = content.selection().unwrap();

    assert_eq!(copied.lines().collect::<Vec<_>>(), source.lines().collect::<Vec<_>>());
    assert!(copied.contains("\t\ty = 2"));
    assert_eq!(edited_merge_lines(&content.text()), source.lines().collect::<Vec<_>>());
}

fn top_level_keys(text: &str) -> Vec<String> {
    drukhal_core::paradox::script::parse(text)
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            drukhal_core::paradox::script::Entry::Assign { key, .. } => Some(key.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn lint_puts_a_block_pasted_before_the_previous_closing_brace_back_at_top_level() {
    let broken = format!("{BLOCK_A}b = {{\n\ty = 2\n{BLOCK_C}}}\n");
    let mut state = State::new();
    state.merge_editor = code_editor::Content::with_text(&broken);
    state.merged = Some(edited_merge_lines(&broken));

    let notice = state.lint_merge();

    let fixed = state.merge_editor.text();
    assert_eq!(top_level_keys(&fixed), vec!["a", "b", "c"], "{fixed}");
    assert_eq!(state.undo.len(), 1, "the repair is one undo step");
    assert_eq!(state.undo[0], Some(edited_merge_lines(&broken)));
    assert_eq!(state.merged, Some(edited_merge_lines(&fixed)));
    assert!(notice.is_some_and(|(message, _)| !message.is_empty()));
}

#[test]
fn lint_reports_when_there_is_nothing_to_fix() {
    let mut state = State::new();
    state.merge_editor = code_editor::Content::with_text(BLOCK_A);

    assert_eq!(state.lint_merge(), Some(("No brace problems found".to_owned(), false)));
    assert!(state.undo.is_empty());
}

fn editing_state(text: &str) -> State {
    let mut state = State::new();
    state.editing = true;
    state.merge_editor = code_editor::Content::with_text(text);
    state.merged = Some(edited_merge_lines(text));
    state
}

#[test]
fn cutting_removes_the_selection_from_the_merge() {
    let mut state = editing_state("one\ntwo");
    state.merge_editor.perform(text_editor::Action::SelectAll);

    let _clipboard = state.cut_selection();

    assert_eq!(state.merge_editor.text(), "");
    assert_eq!(state.merged, Some(Vec::<String>::new()));
}

#[test]
fn cutting_without_a_selection_changes_nothing() {
    let mut state = editing_state("one\ntwo");

    let _clipboard = state.cut_selection();

    assert_eq!(state.merge_editor.text(), "one\ntwo");
}

#[test]
fn pasting_inserts_at_the_caret_and_updates_the_merge() {
    let mut state = editing_state("ab");
    state.merge_editor.move_to(text_editor::Cursor {
        position: text_editor::Position { line: 0, column: 1 },
        selection: None,
    });

    state.paste_text(Some("X\n\tY".to_owned()));

    assert_eq!(state.merge_editor.text(), "aX\n\tYb");
    assert_eq!(state.merged, Some(vec!["aX".to_owned(), "\tYb".to_owned()]));
}

#[test]
fn pasting_an_empty_clipboard_changes_nothing() {
    let mut state = editing_state("ab");

    state.paste_text(None);

    assert_eq!(state.merge_editor.text(), "ab");
}

#[test]
fn lint_says_so_when_the_braces_cannot_be_fixed() {
    let mut state = editing_state("a = \"unterminated\n");

    let notice = state.lint_merge();

    assert_eq!(notice, Some(("The braces couldn't be fixed automatically".to_owned(), true)));
    assert!(state.undo.is_empty());
    assert_eq!(state.merge_editor.text(), "a = \"unterminated\n");
}

#[test]
fn only_script_files_can_be_linted() {
    assert!(is_script_path("common/buildings/a.txt"));
    assert!(is_script_path("interface/B.GUI"));
    assert!(is_script_path("gfx/x.gfx"));
    assert!(!is_script_path("localisation/english/a_l_english.yml"));
}

fn file_source(label: &str, text: &str) -> Source {
    Source {
        label: label.into(),
        file: "common/buildings/a.txt".into(),
        text: text.into(),
    }
}

#[test]
fn a_hand_merge_may_leave_a_mods_additions_out() {
    let sources = [
        file_source("Mod A", "a = {\n\tx = 1\n}\n"),
        file_source("Mod B", "a = {\n\tx = 1\n}\nb = {\n\ty = 2\n}\n"),
    ];
    let checked = drukhal_core::merge::validate::validate_file("common/buildings/a.txt", "a = {\n\tx = 1\n}\n", None, &sources, None);
    assert!(checked.error_summary().is_some(), "the strict check refuses it");

    let verdict = manual_file_check(&checked);

    assert_eq!(verdict, Ok(Some("Left out: changes from Mod B".to_owned())));
}

#[test]
fn a_hand_merge_with_a_syntax_error_is_still_refused() {
    let sources = [file_source("Mod B", "a = {\n\tx = 1\n}\nb = {\n\ty = 2\n}\n")];
    let checked = drukhal_core::merge::validate::validate_file("common/buildings/a.txt", "a = {\n\tx = 1\n", None, &sources, None);

    assert!(manual_file_check(&checked).is_err());
}

#[test]
fn pane_data_finds_blocks_and_is_cached_until_the_merge_changes() {
    let versions = sample_versions();
    let merge = "a\nx";
    let data = compute_pane_data(&versions, 0, merge, Compare::Merge, false);
    assert!(data.block.iter().flatten().any(|b| *b == Block { version: 0, hunk: 0 }));
    assert!(data.differs[1], "the changed line is highlighted");
    assert!(!data.differs[0], "a shared line is not");

    let mut state = State::new();
    state.selected = Some(Item::Object(0));
    state.versions = Some(Arc::new(versions));
    let first = state.pane_data_for(0);
    assert!(Arc::ptr_eq(&first, &state.pane_data_for(0)), "a redraw reuses the cached diff");
    state.change = Some(Change { version: 0, hunk: 0 });
    assert!(Arc::ptr_eq(&first, &state.pane_data_for(0)), "moving the selected difference reuses the diff");
}

fn three_pane_state() -> State {
    let source = |label: &str, text: &str| Source {
        label: label.into(),
        file: "f.txt".into(),
        text: text.into(),
    };
    let versions = Versions {
        item: Item::Object(0),
        vanilla: None,
        sources: vec![
            source("A", "a\nb\nc\nd\nE1\nf"),
            source("B", "a\nB2\nc\nd\ne\nf"),
            source("C", "a\nb\nc\nd\ne\nf"),
        ],
        positions: vec![0, 1, 2],
        prints: Vec::new(),
        missing: Vec::new(),
        winner: Some((2, conflicts::Reason::LastFile)),
        inline: Vec::new(),
    };
    let mut state = editing_state("a\nb\nc\nd\ne\nf");
    state.selected = Some(Item::Object(0));
    state.source_editors = versions.sources.iter().map(|s| code_editor::Content::with_text(&s.text)).collect();
    state.versions = Some(Arc::new(versions));
    state
}

#[test]
fn the_selected_difference_lights_only_the_pane_it_comes_from() {
    let mut state = three_pane_state();

    state.change = Some(Change { version: 0, hunk: 0 });
    assert_eq!(
        (state.lit_lines(0), state.lit_lines(1)),
        (4..5, 0..0),
        "version B's own first difference is not the selected one"
    );
    assert_eq!(state.lit_lines(3), 4..5, "the draft shows the lines that version A's change would replace");

    state.change = Some(Change { version: 1, hunk: 0 });
    assert_eq!((state.lit_lines(0), state.lit_lines(1)), (0..0, 1..2));
    assert_eq!(state.lit_lines(3), 1..2);

    state.change = None;
    assert_eq!((state.lit_lines(0), state.lit_lines(3)), (0..0, 0..0));
}

#[test]
fn a_pane_scrolled_past_its_end_maps_to_its_last_line() {
    assert_eq!(clamp_top(250.4, 100), 99);
    assert_eq!(clamp_top(-3.0, 100), 0);
    assert_eq!(clamp_top(12.6, 100), 13);
    assert_eq!(clamp_top(5.0, 0), 0);
}

#[test]
fn rebuilding_the_draft_keeps_the_cursor_and_the_first_visible_line() {
    let text: String = (0..200).map(|n| format!("line {n}\n")).collect();
    let mut old = code_editor::Content::with_text(&text);
    old.move_to(text_editor::Cursor {
        position: text_editor::Position { line: 5, column: 3 },
        selection: None,
    });
    old.scroll_to_line(60);
    let before = old.scroll_top().unwrap();
    assert!(before > 50.0, "the draft really scrolled: {before}");

    let fresh = rebuilt(&old, &format!("{text}extra\n"));

    let cursor = fresh.cursor().position;
    assert_eq!((cursor.line, cursor.column), (5, 3));
    assert!(
        (fresh.scroll_top().unwrap() - before).abs() <= 1.0,
        "kept the view: {:?} vs {before}",
        fresh.scroll_top()
    );
}

#[test]
fn rejection_summary_counts_the_other_errors_beside_dropped_additions() {
    let mut checked = checked(Err("it failed".to_owned()));
    checked.problems = vec![
        dropped("Mod A", "Missing additions from Mod A: x, y"),
        error("The braces don't match"),
        error("A key repeats"),
    ];

    let rejection = Rejection::from_checked(&checked, "it failed");

    assert_eq!(rejection.others_text().as_deref(), Some("2 other problems"));
    assert_eq!(rejection.reason(), "it left out 2 changes from Mod A and has 2 other problems");
}

#[test]
fn rejection_with_only_dropped_additions_mentions_no_other_problems() {
    let mut checked = checked(Err("it failed".to_owned()));
    checked.problems = vec![dropped("Mod A", "Missing additions from Mod A: x")];

    let rejection = Rejection::from_checked(&checked, "it failed");

    assert_eq!(rejection.others_text(), None);
    assert_eq!(rejection.reason(), "it left out 1 change from Mod A");
}

#[test]
fn the_reasoning_panel_counts_as_at_the_end_only_near_its_bottom() {
    assert!(at_end(420.0, 180.0, 600.0), "exactly at the end");
    assert!(at_end(415.0, 180.0, 600.0), "a few pixels short still follows");
    assert!(!at_end(200.0, 180.0, 600.0), "scrolled up reads earlier text");
    assert!(at_end(0.0, 180.0, 90.0), "text that fits is always at its end");
}

#[test]
fn alt_chords_follow_the_gtk_app() {
    use keyboard::key::Named;
    let alt = keyboard::Modifiers::ALT;
    let named = |n| keyboard::Key::Named(n);
    let ch = keyboard::Key::Character;
    assert!(matches!(chord(named(Named::PageDown), alt), Some(Message::Step(1))));
    assert!(matches!(chord(named(Named::PageUp), alt), Some(Message::Step(-1))));
    assert!(matches!(chord(named(Named::ArrowLeft), alt), Some(Message::UseVersion(Side::Left))));
    assert!(matches!(chord(named(Named::ArrowRight), alt), Some(Message::UseVersion(Side::Right))));
    assert!(matches!(chord(named(Named::ArrowDown), alt), Some(Message::StepChange(1))));
    assert!(matches!(chord(named(Named::ArrowUp), alt), Some(Message::StepChange(-1))));
    assert!(matches!(chord(ch("t"), alt), Some(Message::TakeChange)));
    assert!(matches!(chord(ch("m"), alt), Some(Message::MergeAi)));
    assert!(matches!(chord(ch("e"), alt), Some(Message::MergeTool)));
    assert!(matches!(chord(ch("z"), alt), Some(Message::Undo)));
    assert!(matches!(chord(ch("s"), alt), Some(Message::SaveMerge)));
    assert!(matches!(chord(ch("i"), alt), Some(Message::OpenIgnore)));
    assert!(matches!(chord(ch("c"), alt), Some(Message::CopyOver)));
    assert!(matches!(chord(ch("]"), alt), Some(Message::StepBlock(1))));
    assert!(matches!(chord(ch("a"), alt), Some(Message::ApplyFocused(Op::Above))));
    assert!(matches!(chord(ch("b"), alt), Some(Message::ApplyFocused(Op::Below))));
    assert!(matches!(chord(ch("r"), alt), Some(Message::ApplyFocused(Op::Replace))));
}

#[test]
fn plain_letters_and_other_modifiers_are_not_chords() {
    let ch = keyboard::Key::Character;
    assert!(chord(ch("s"), keyboard::Modifiers::empty()).is_none(), "typing an s stays typing");
    assert!(chord(ch("s"), keyboard::Modifiers::ALT | keyboard::Modifiers::SHIFT).is_none());
    assert!(chord(ch("q"), keyboard::Modifiers::ALT).is_none());
    assert!(matches!(chord(ch("s"), keyboard::Modifiers::CTRL), Some(Message::SaveMerge)));
    assert!(matches!(
        chord(ch("f"), keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT),
        Some(Message::MenuLint)
    ));
    assert!(plain_key(ch("j")).is_some_and(|m| matches!(m, Message::Step(1))));
}

#[test]
fn a_saved_merge_that_changed_since_is_open_not_done() {
    assert_eq!(standing(true, false, false, false), Status::Done);
    assert_eq!(standing(true, true, false, false), Status::Stale);
    assert_eq!(standing(true, true, false, true), Status::Stale, "files too");
    assert_eq!(standing(false, false, true, false), Status::Simple);
    assert_eq!(standing(false, false, false, true), Status::File);
    assert_eq!(standing(false, false, false, false), Status::NeedsMerge);
}

fn stale(object: Option<(&str, &str)>, path: &str, untracked: bool) -> patch::Stale {
    patch::Stale {
        object: object.map(|(c, k)| (c.to_owned(), k.to_owned())),
        path: path.into(),
        reasons: Vec::new(),
        untracked,
        base_game: false,
        content: false,
        unmerged: false,
        pick: None,
    }
}

#[test]
fn staleness_finds_the_merge_by_object_or_file_and_ignores_untracked_ones() {
    let list = [
        stale(Some(("common/buildings", "lab")), "x.txt", false),
        stale(None, "gfx/Pic.dds", false),
        stale(Some(("events", "e1")), "y.txt", true),
    ];

    assert!(is_stale(&list, Some(("common/buildings", "lab")), ""));
    assert!(!is_stale(&list, Some(("common/buildings", "farm")), ""));
    assert!(is_stale(&list, None, "gfx/pic.dds"), "file paths compare without case");
    assert!(!is_stale(&list, None, "x.txt"), "an object merge's generated file is not a file merge");
    assert!(!is_stale(&list, Some(("events", "e1")), ""), "untracked merges aren't known to be out of date");
    assert_eq!(outdated_count(&list), 2);
}

fn analysis_of(objects: &[(&str, &[usize])], files: &[(&str, &[usize])]) -> Analysis {
    let report = conflicts::Report {
        objects: objects
            .iter()
            .map(|(key, mods)| ObjectConflict {
                category: "common/buildings".into(),
                key: (*key).into(),
                definitions: mods
                    .iter()
                    .map(|&m| conflicts::Definition {
                        mod_position: m,
                        file: "f.txt".into(),
                    })
                    .collect(),
            })
            .collect(),
        files: files
            .iter()
            .map(|(path, mods)| FileConflict {
                path: (*path).into(),
                mods: mods.to_vec(),
            })
            .collect(),
        ..Default::default()
    };
    Analysis {
        revision: 0,
        names: vec!["Alpha".into(), "Beta".into(), "Gamma".into()],
        ids: vec!["a".into(), "b".into(), "c".into()],
        roots: vec![None; 3],
        report,
        simple: Default::default(),
        depends_on: Vec::new(),
        vanilla_fios: Vec::new(),
        seconds: 0.0,
    }
}

fn queue_state(analysis: Analysis) -> State {
    let mut state = State::new();
    state.queue = (0..analysis.report.objects.len())
        .map(Item::Object)
        .chain((0..analysis.report.files.len()).map(Item::File))
        .collect();
    state.analysis = Some(Arc::new(analysis));
    state.regroup();
    state
}

#[test]
fn outdated_merges_stay_in_the_open_part_of_the_queue() {
    let state = queue_state(analysis_of(&[("one", &[0, 1]), ("two", &[0, 1]), ("three", &[0, 1])], &[]));
    let status = |item: Item| match item {
        Item::Object(0) => Status::Done,
        Item::Object(1) => Status::Stale,
        _ => Status::NeedsMerge,
    };

    assert_eq!(
        state.shown_by(&status),
        vec![Item::Object(1), Item::Object(2), Item::Object(0)],
        "only the done one goes last"
    );
    assert_eq!(state.first_open_by(&status), Some(Item::Object(1)));
}

#[test]
fn after_saving_the_next_open_conflict_may_be_an_outdated_one() {
    let mut state = queue_state(analysis_of(&[("one", &[0, 1]), ("two", &[0, 1]), ("three", &[0, 1])], &[]));
    state.selected = Some(Item::Object(0));
    let status = |item: Item| match item {
        Item::Object(1) => Status::Stale,
        _ => Status::Done,
    };

    assert_eq!(state.next_open_by(&status), Some(Item::Object(1)));
}

#[test]
fn needs_merge_filter_includes_outdated_merges() {
    let mut state = queue_state(analysis_of(&[("one", &[0, 1]), ("two", &[0, 1]), ("three", &[0, 1])], &[]));
    state.filter = Filter::NeedsMerge;
    let status = |item: Item| match item {
        Item::Object(0) => Status::Stale,
        Item::Object(1) => Status::Done,
        _ => Status::NeedsMerge,
    };

    assert_eq!(state.shown_by(&status), vec![Item::Object(0), Item::Object(2)]);
}

#[test]
fn filtering_by_a_mod_keeps_the_objects_and_files_it_is_part_of() {
    let mut state = queue_state(analysis_of(
        &[("ab", &[0, 1]), ("bc", &[1, 2]), ("ac", &[0, 2])],
        &[("gfx/x.dds", &[1, 2]), ("gfx/y.dds", &[0, 1])],
    ));
    let open = |_: Item| Status::NeedsMerge;

    state.mod_filter = Some("c".to_owned());
    state.regroup();
    assert_eq!(state.shown_by(&open), vec![Item::Object(1), Item::Object(2), Item::File(0)]);

    state.mod_filter = Some("a".to_owned());
    state.regroup();
    assert_eq!(state.shown_by(&open), vec![Item::Object(0), Item::Object(2), Item::File(1)]);

    state.mod_filter = None;
    state.regroup();
    assert_eq!(state.shown_by(&open).len(), 5, "clearing the filter shows everything");
}

#[test]
fn the_mod_picker_lists_the_mods_with_conflicts_and_the_filtered_one() {
    let a = analysis_of(&[("ab", &[0, 1])], &[]);
    let queue = [Item::Object(0)];
    let names = |choices: Vec<ModChoice>| choices.into_iter().map(|c| c.name).collect::<Vec<_>>();

    assert_eq!(names(mod_choices(&a, &queue, None)), vec!["All Mods", "Alpha", "Beta"]);
    assert_eq!(
        names(mod_choices(&a, &queue, Some("c"))),
        vec!["All Mods", "Alpha", "Beta", "Gamma"],
        "a filtered mod with no conflicts stays pickable"
    );
    assert!(mod_choices(&analysis_of(&[], &[]), &[], None).is_empty(), "nothing to choose between");
}

#[test]
fn copy_over_puts_a_left_selection_into_the_merge() {
    let mut state = three_pane_state();
    state.source_editors[0].perform(text_editor::Action::SelectAll);

    let notice = state.copy_over();

    assert_eq!(notice, None);
    assert_eq!(
        state.merge_editor.text(),
        "a\nb\nc\nd\nE1\nfa\nb\nc\nd\ne\nf",
        "the selection lands at the merge's cursor"
    );
    assert_eq!(state.merged, Some(edited_merge_lines(&state.merge_editor.text())));
    assert_eq!(state.undo.len(), 1);
}

#[test]
fn copy_over_without_a_selection_takes_the_highlighted_difference_as_whole_lines() {
    let mut state = three_pane_state();
    state.change = Some(Change { version: 0, hunk: 0 });

    state.copy_over();

    assert_eq!(state.merge_editor.text(), "E1\na\nb\nc\nd\ne\nf");
}

#[test]
fn copy_over_says_so_when_there_is_nothing_to_copy() {
    let mut state = three_pane_state();

    let notice = state.copy_over();

    assert!(notice.is_some_and(|(_, error)| !error));
    assert_eq!(state.merge_editor.text(), "a\nb\nc\nd\ne\nf");
}

#[test]
fn any_action_that_moves_the_drafts_view_scrolls_the_other_panes_along() {
    let text: String = (0..300).map(|n| format!("line {n}\n")).collect();
    let source = |label: &str| Source {
        label: label.into(),
        file: "f.txt".into(),
        text: text.clone(),
    };
    let mut state = editing_state(&text);
    state.selected = Some(Item::Object(0));
    state.source_editors = vec![code_editor::Content::with_text(&text), code_editor::Content::with_text(&text)];
    state.versions = Some(Arc::new(Versions {
        item: Item::Object(0),
        vanilla: None,
        sources: vec![source("A"), source("B")],
        positions: vec![0, 1],
        prints: Vec::new(),
        missing: Vec::new(),
        winner: Some((1, conflicts::Reason::LastFile)),
        inline: Vec::new(),
    }));

    let _ = state.act_on_pane(2, |s| s.merge_editor.scroll_to_line(120));

    assert!(state.merge_editor.scroll_top().unwrap() > 100.0, "the draft moved");
    assert!(
        (state.source_editors[0].scroll_top().unwrap() - state.merge_editor.scroll_top().unwrap()).abs() <= 1.0,
        "the other pane kept up: {:?}",
        state.source_editors[0].scroll_top()
    );
}

const HUNDRED: usize = 100;

/// Version A differs from the merge on line 50 only; B is the merge, and
/// the dedicated draft pane follows both source panes.
fn long_state() -> State {
    let long: String = (0..HUNDRED).map(|n| format!("line {n}\n")).collect();
    let other = long.replace("line 50\n", "other 50\n");
    let source = |label: &str, text: &str| Source {
        label: label.into(),
        file: "f.txt".into(),
        text: text.into(),
    };
    let mut state = editing_state(&long);
    state.selected = Some(Item::Object(0));
    state.source_editors = vec![code_editor::Content::with_text(&other), code_editor::Content::with_text(&long)];
    let sources = vec![source("A", &other), source("B", &long)];
    state.versions = Some(Arc::new(Versions {
        item: Item::Object(0),
        vanilla: None,
        sources,
        positions: vec![0, 1],
        prints: Vec::new(),
        missing: Vec::new(),
        winner: Some((1, conflicts::Reason::LastFile)),
        inline: Vec::new(),
    }));
    state
}

#[test]
fn changed_lines_only_folds_what_the_read_only_pane_shares_with_the_merge() {
    let mut state = long_state();

    state.fold = true;
    state.refresh_folds();

    assert_eq!(state.foldings[0], Folding::new(vec![0..47, 54..100]));
    assert_eq!(state.source_editors[0].line_count(), 9, "a marker, seven lines, a marker");
    assert_eq!(state.source_editors[0].line(0).unwrap().text, "⋯ 47 unchanged lines · click to show");
    assert_eq!(state.source_editors[0].line(4).unwrap().text, "other 50");
    assert_eq!(state.merge_editor.line_count(), HUNDRED + 1, "the draft is never folded");
    assert_eq!((state.shown_line(0, 50), state.shown_line(0, 10), state.shown_line(0, 99)), (4, 0, 8));
    assert_eq!((state.version_line(0, 4), state.version_line(0, 0), state.version_line(0, 8)), (50, 0, 54));
}

#[test]
fn turning_changed_lines_only_off_gives_every_line_back() {
    let mut state = long_state();
    state.fold = true;
    state.refresh_folds();

    state.fold = false;
    state.refresh_folds();

    assert_eq!(state.source_editors[0].line_count(), HUNDRED + 1);
    assert_eq!(state.source_editors[0].line(50).unwrap().text, "other 50");
    assert_eq!(state.shown_line(0, 50), 50);
}

#[test]
fn an_opened_fold_stays_open_and_the_rest_stay_folded() {
    let mut state = long_state();
    state.fold = true;
    state.refresh_folds();

    state.opened_folds.insert((0, 0));
    state.refresh_folds();

    assert_eq!(state.foldings[0], Folding::new(std::iter::once(54..100).collect()));
    assert_eq!(state.source_editors[0].line_count(), 55);
    assert_eq!(state.source_editors[0].line(50).unwrap().text, "other 50");
}

#[test]
fn a_click_on_a_folds_marker_opens_it_and_one_on_a_line_does_not() {
    let mut state = long_state();
    state.fold = true;
    state.refresh_folds();
    let at = |line| text_editor::Cursor {
        position: text_editor::Position { line, column: 0 },
        selection: None,
    };

    state.source_editors[0].move_to(at(4));
    state.open_fold_at_cursor(0);
    assert_eq!(state.foldings[0], Folding::new(vec![0..47, 54..100]), "line 4 is a changed line");

    state.source_editors[0].move_to(at(0));
    state.open_fold_at_cursor(0);
    assert_eq!(
        state.foldings[0],
        Folding::new(std::iter::once(54..100).collect()),
        "line 0 was the first marker"
    );
    assert_eq!(state.source_editors[0].line_count(), 55);
}

#[test]
fn scrolling_either_side_of_a_folded_pane_lands_on_the_matching_line() {
    let mut state = long_state();
    state.fold = true;
    state.refresh_folds();

    let _ = state.act_on_pane(2, |s| s.merge_editor.scroll_to_line(50));
    assert_eq!(
        state.source_editors[0].scroll_top().unwrap().round() as usize,
        4,
        "merge line 50 sits on the fifth shown line"
    );

    let _ = state.act_on_pane(0, |s| s.source_editors[0].scroll_to_line(8));
    assert_eq!(
        state.merge_editor.scroll_top().unwrap().round() as usize,
        54,
        "the last marker's line, 54, is the first it hides"
    );
}

#[test]
fn stepping_to_a_difference_scrolls_the_hunk_first_into_view() {
    let text: String = (0..300).map(|n| format!("line {n}\n")).collect();
    let other = text.replace("line 250\n", "other 250\n");
    let source = |label: &str, value: &str| Source {
        label: label.into(),
        file: "f.txt".into(),
        text: value.into(),
    };
    let mut state = editing_state(&text);
    state.selected = Some(Item::Object(0));
    state.source_editors = vec![code_editor::Content::with_text(&other), code_editor::Content::with_text(&text)];
    state.versions = Some(Arc::new(Versions {
        item: Item::Object(0),
        vanilla: None,
        sources: vec![source("A", &other), source("B", &text)],
        positions: vec![0, 1],
        prints: Vec::new(),
        missing: Vec::new(),
        winner: Some((1, conflicts::Reason::LastFile)),
        inline: Vec::new(),
    }));

    state.source_editors[0].scroll_to_line(299);
    state.source_editors[1].scroll_to_line(299);
    state.merge_editor.scroll_to_line(299);
    state.change = Some(Change { version: 0, hunk: 0 });

    let _ = state.scroll_to_change();

    assert_eq!(
        state.source_editors[0].scroll_top().unwrap().round() as usize,
        250,
        "the pane with the difference scrolls to the hunk's first line"
    );
    assert_eq!(
        state.source_editors[1].scroll_top().unwrap().round() as usize,
        250,
        "the aligned version pane follows"
    );
    assert_eq!(state.merge_editor.scroll_top().unwrap().round() as usize, 250, "the merge draft follows along");
}

#[test]
fn right_clicking_a_folded_pane_finds_the_block_by_its_version_line() {
    let mut state = long_state();
    state.fold = true;
    state.refresh_folds();

    let (shown, line) = (4, state.version_line(0, 4));

    assert_eq!(line, 50);
    assert_eq!(block_at_line(&state.pane_data_for(0), line), Some(Block { version: 0, hunk: 0 }));
    assert_eq!(state.shown_line(0, line), shown);
}

#[test]
fn a_folded_pane_tints_its_markers_and_keeps_the_difference_tint_on_its_line() {
    let mut state = long_state();
    state.fold = true;
    state.refresh_folds();
    let tints = line_tints(&state.pane_data_for(0), false, 0..0);

    let shown = state.foldings[0].per_shown(&tints, LineTint::Folded);

    assert_eq!(shown.len(), 9);
    assert_eq!((shown[0], shown[4], shown[8]), (LineTint::Folded, LineTint::Differs, LineTint::Folded));
}

#[test]
fn nothing_folds_while_the_pane_and_the_merge_agree() {
    let mut state = long_state();
    state.merged = Some(state.versions.as_ref().unwrap().sources[0].text.lines().map(str::to_owned).collect());
    state.fold = true;

    state.refresh_folds();

    assert_eq!(state.source_editors[0].line_count(), HUNDRED + 1);
}

#[test]
fn a_fold_follows_the_merge_as_it_is_edited() {
    let mut state = long_state();
    state.fold = true;
    state.refresh_folds();

    state.set_merged(&state.merge_lines().join("\n").replace("line 80", "edited 80"), true);

    assert_eq!(state.foldings[0], Folding::new(vec![0..47, 54..77, 84..100]));
}

#[test]
fn ignore_spacing_drops_the_blocks_that_only_differ_in_indentation() {
    let mut state = long_state();
    let sources = &state.versions.as_ref().unwrap().sources;
    let reindented = sources[0].text.replace("line 20\n", "  line   20\n");
    state.versions = Some(Arc::new(two_versions(&reindented, &sources[1].text)));

    let strict = flagged(&state.pane_data_for(0)).len();
    state.ignore_spacing = true;
    let loose = flagged(&state.pane_data_for(0)).len();

    assert_eq!((strict, loose), (2, 1), "only line 50 still differs once spacing is ignored");
}

#[test]
fn inline_scripts_are_compared_for_each_version_with_the_one_the_game_uses() {
    let dir = std::env::temp_dir().join("drukhal-inline-differences");
    let _ = std::fs::remove_dir_all(&dir);
    for (mod_dir, body) in [("alpha", "a = 1"), ("beta", "a = 2")] {
        std::fs::create_dir_all(dir.join(mod_dir).join("common/inline_scripts")).unwrap();
        std::fs::write(dir.join(mod_dir).join("common/inline_scripts/shared.txt"), body).unwrap();
    }
    let mut analysis = analysis_of(&[], &[]);
    analysis.roots = vec![Some(dir.join("alpha")), Some(dir.join("beta")), None];
    let source = |label: &str| Source {
        label: label.into(),
        file: "f.txt".into(),
        text: "x = { inline_script = shared }".into(),
    };

    let found = inline_differences(&analysis, &[source("Alpha"), source("Beta")], &[0, 1], Some(1), None);

    assert_eq!(found.len(), 2);
    assert_eq!(found[0].len(), 1, "Alpha's copy of the script differs from Beta's, which the game uses");
    assert_eq!(
        (found[0][0].left.source_label.as_str(), found[0][0].right.source_label.as_str()),
        ("Beta", "Alpha")
    );
    assert!(found[1].is_empty(), "the version the game uses has nothing to compare with itself");
}

#[test]
fn the_base_game_diff_is_computed_once_with_the_drafts_pane_data() {
    let mut versions = two_versions("a\nb\nc", "a\nx\nc");
    versions.vanilla = Some(Source {
        label: "Base game".into(),
        file: "f.txt".into(),
        text: "a\nb\nc".into(),
    });

    let draft = compute_pane_data(&versions, editable_version(&versions), "a\nx\nc", Compare::Base, false);
    let read_only = compute_pane_data(&versions, 0, "a\nx\nc", Compare::Base, false);
    let merge_view = compute_pane_data(&versions, editable_version(&versions), "a\nx\nc", Compare::Merge, false);

    assert_eq!(draft.base_diff.hunks.len(), 1, "the merge differs from the base game in one place");
    assert!(
        read_only.base_diff.rows.is_empty() && merge_view.base_diff.rows.is_empty(),
        "nothing is computed that no one scrolls by"
    );
}

#[test]
fn rebuilding_with_shorter_text_puts_the_cursor_on_the_last_line() {
    let mut old = code_editor::Content::with_text("one\ntwo\nthree\nfour\nfive");
    old.move_to(text_editor::Cursor {
        position: text_editor::Position { line: 4, column: 3 },
        selection: None,
    });

    let fresh = rebuilt(&old, "one\ntw");

    let cursor = fresh.cursor().position;
    assert_eq!((cursor.line, cursor.column), (1, 2));
}

#[test]
fn a_mod_filter_is_dropped_when_the_scan_no_longer_has_the_mod() {
    let ids = vec!["a".to_owned(), "b".to_owned()];
    assert_eq!(surviving_filter(Some("b".into()), &ids), Some("b".to_owned()));
    assert_eq!(surviving_filter(Some("gone".into()), &ids), None);
    assert_eq!(surviving_filter(None, &ids), None);
}

#[test]
fn using_a_side_is_refused_while_the_draft_has_edits() {
    let mut state = three_pane_state();
    state.merged = Some(edited_merge_lines("a\nb\nc\nd\ne\nf"));
    assert!(!state.draft_edited(), "a draft equal to the winner's text has no edits");
    state.merged = Some(edited_merge_lines("a\nmine\nc"));
    assert!(state.draft_edited());
}

#[test]
fn brackets_are_found_by_key_position_for_alt_chords() {
    use keyboard::key::{Code, Physical};
    let umlaut = keyboard::Key::Character("ü".into());
    let key = normalized(&umlaut, Physical::Code(Code::BracketLeft), keyboard::Modifiers::ALT);
    assert!(matches!(chord(key.as_ref(), keyboard::Modifiers::ALT), Some(Message::StepBlock(-1))));
    let typed = normalized(&umlaut, Physical::Code(Code::BracketLeft), keyboard::Modifiers::empty());
    assert_eq!(typed, umlaut, "typing is untouched without Alt");
}

fn analysis_in_folders(objects: &[(&str, &str, &[usize])], files: &[(&str, &[usize])]) -> Analysis {
    let mut analysis = analysis_of(&[], files);
    analysis.report.objects = objects
        .iter()
        .map(|(category, key, mods)| ObjectConflict {
            category: (*category).into(),
            key: (*key).into(),
            definitions: mods
                .iter()
                .map(|&m| conflicts::Definition {
                    mod_position: m,
                    file: "f.txt".into(),
                })
                .collect(),
        })
        .collect();
    analysis
}

fn titles(state: &State) -> Vec<&str> {
    state.groups.iter().map(|g| g.title.as_str()).collect()
}

#[test]
fn the_queue_is_grouped_by_folder_with_object_folders_first() {
    let state = queue_state(analysis_in_folders(
        &[("events", "e1", &[0, 1]), ("common/buildings", "lab", &[0, 1]), ("events", "e2", &[1, 2])],
        &[("gfx/a.dds", &[0, 1]), ("top.txt", &[0, 1]), ("gfx/b.dds", &[1, 2])],
    ));

    assert_eq!(titles(&state), vec!["common/buildings", "events", "Overridden Files", "Overridden Files · gfx"]);
    assert_eq!(state.groups[1].items, vec![Item::Object(0), Item::Object(2)]);
    assert_eq!(state.groups[3].items, vec![Item::File(0), Item::File(2)]);
    assert_eq!(state.groups[1].key, "objects-in:events");
    assert_eq!(state.groups[3].key, "files-in:gfx");
    assert_eq!(state.groups[2].folder, None, "a rule can't name the root folder");
}

#[test]
fn stepping_through_the_queue_follows_the_folders_as_drawn() {
    let state = queue_state(analysis_in_folders(
        &[("events", "e1", &[0, 1]), ("common/buildings", "lab", &[0, 1]), ("events", "e2", &[1, 2])],
        &[],
    ));

    let order = state.shown_by(&|_| Status::NeedsMerge);

    assert_eq!(order, vec![Item::Object(1), Item::Object(0), Item::Object(2)]);
}

#[test]
fn searching_keeps_only_the_folders_with_a_match() {
    let mut state = queue_state(analysis_in_folders(
        &[("events", "e1", &[0, 1]), ("common/buildings", "lab", &[0, 1])],
        &[("gfx/a.dds", &[0, 1])],
    ));

    state.search = "LAB".to_owned();
    state.regroup();

    assert_eq!(titles(&state), vec!["common/buildings"]);
    assert_eq!(state.listing.len(), 3, "the keyboard order doesn't depend on the search");
}

#[test]
fn ignored_conflicts_say_what_hides_them() {
    let a = analysis_in_folders(
        &[
            ("events", "own", &[0, 1]),
            ("common/buildings", "in_folder", &[0, 1]),
            ("common/buildings", "other", &[0, 1]),
        ],
        &[("gfx/a.dds", &[0, 1]), ("sound/x.wav", &[0, 1]), ("interface/y.gui", &[1, 2])],
    );
    let keys: BTreeSet<String> = ["object:events:own", "objects-in:common/buildings", "file:sound/x.wav"]
        .map(str::to_owned)
        .into();
    let rules = Rules::parse("gfx/**");
    let depends_on = vec![BTreeSet::new(), BTreeSet::from([0]), BTreeSet::from([0, 1])];
    let ignores = Ignores {
        keys: &keys,
        changed: &BTreeSet::new(),
        rules: &rules,
        names: &a.names,
        dependencies: Some(&depends_on),
    };

    let ignored = ignored_items(&a, &ignores);

    assert_eq!(ignored.get(&Item::Object(0)), Some(&Why::Item));
    assert_eq!(ignored.get(&Item::Object(1)), Some(&Why::Folder));
    assert_eq!(ignored.get(&Item::Object(2)), Some(&Why::Folder));
    assert_eq!(ignored.get(&Item::File(0)), Some(&Why::Rule(0)));
    assert_eq!(ignored.get(&Item::File(1)), Some(&Why::Item));
    assert_eq!(ignored.get(&Item::File(2)), Some(&Why::Dependencies));
}

#[test]
fn an_ignored_conflict_is_neither_open_nor_counted() {
    let mut state = queue_state(analysis_in_folders(&[("events", "e1", &[0, 1]), ("events", "e2", &[0, 1])], &[]));
    state.ignored.insert(Item::Object(0), Why::Item);
    let status = |item: Item| if item == Item::Object(0) { Status::Ignored } else { Status::NeedsMerge };

    assert_eq!(
        state.first_open_by(&status),
        Some(Item::Object(1)),
        "an ignored conflict isn't the next one to merge"
    );
    let standing: HashMap<Item, Status> = [(Item::Object(0), Status::Ignored), (Item::Object(1), Status::Done)].into();
    assert_eq!(state.progress(&standing), (1, 1), "ignored conflicts count for neither total nor done");
}

fn library_without_disk() -> Library {
    Library {
        user_dir: PathBuf::from("user"),
        backup_dir: PathBuf::from("backups"),
        collections_path: std::env::temp_dir().join(format!("drukhal-test-collections-{}.json", std::process::id())),
        settings_path: std::env::temp_dir().join(format!("drukhal-test-settings-{}.json", std::process::id())),
        game: None,
        settings: drukhal_core::settings::Settings::default(),
        collections: drukhal_core::mods::collections::Collections::starting_with(Vec::new()),
        state: drukhal_core::load_order_state::State::new(Vec::new()),
        error: None,
        issues: HashMap::new(),
        workshop_signals: HashMap::new(),
        patch: None,
        stale: Vec::new(),
        analysis: None,
        last_session: None,
        saves: 0,
        moving_patch: false,
    }
}

fn scanned_state() -> State {
    let mut state = State::new();
    state.analysis = Some(Arc::new(analysis_in_folders(
        &[("events", "e1", &[0, 1]), ("events", "e2", &[0, 1]), ("common/buildings", "lab", &[0, 1])],
        &[],
    )));
    state
}

/// A library whose merged patch is open in a fresh folder, and already
/// in the load order, so saving writes nothing outside that folder.
fn library_with_open_patch(name: &str) -> (PathBuf, Library) {
    let root = std::env::temp_dir().join(format!("drukhal-conflicts-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("user").join("mod")).unwrap();
    let mut library = library_without_disk();
    library.user_dir = root.join("user");
    library.backup_dir = root.join("backups");
    let (target, _) = library.collections.patch_target(false, |_| false);
    library.patch = Some(patch::Patch::open(&library.user_dir, &target).unwrap());
    let patch_mod = drukhal_core::mods::Mod {
        id: target.id(),
        descriptor: Default::default(),
        content: Some(target.root(&library.user_dir)),
        source: drukhal_core::mods::Source::Local,
        load_position: None,
        error: None,
        steam: None,
        requires: Vec::new(),
    };
    library.state = drukhal_core::load_order_state::State::new(vec![patch_mod]);
    library.state.set_enabled(0, true);
    (root, library)
}

#[test]
fn saving_an_ai_merge_writes_and_records_the_inline_scripts_it_brought() {
    let (root, mut library) = library_with_open_patch("ai-scripts");
    let mut state = queue_state(analysis_in_folders(&[("common/buildings", "lab", &[0, 1])], &[]));
    state.selected = Some(Item::Object(0));
    state.versions = Some(Arc::new(sample_versions()));
    let script = ai::MergedScript {
        name: "MECR/lab_cost".into(),
        script: "cost = 2\n".into(),
        prints: Vec::new(),
    };
    let draft = AiDraft {
        script: "lab = { cost = 2 }".into(),
        notes: "combined".into(),
        scripts: vec![script],
        problem: None,
    };
    let _ = state.update(&mut library, Message::AiDone(Item::Object(0), 0, Ok(draft)));

    let (_, notice) = state.update(&mut library, Message::SaveMerge);

    let patch = library.patch.as_ref().unwrap();
    assert!(matches!(notice, Some((_, false))), "saved without an error: {notice:?}");
    assert_eq!(patch.read_file("common/inline_scripts/MECR/lab_cost.txt").unwrap(), "cost = 2\n");
    assert_eq!(patch.get("common/buildings", "lab").unwrap().scripts, vec!["MECR/lab_cost".to_owned()]);
    std::fs::remove_dir_all(root).unwrap();
}

fn lab_state() -> State {
    let mut state = queue_state(analysis_in_folders(&[("common/buildings", "lab", &[0, 1])], &[]));
    state.selected = Some(Item::Object(0));
    state.versions = Some(Arc::new(sample_versions()));
    state
}

fn lab_script(name: &str) -> ai::MergedScript {
    ai::MergedScript {
        name: name.into(),
        script: "cost = 2\n".into(),
        prints: Vec::new(),
    }
}

#[test]
fn undoing_an_ai_merge_takes_its_inline_scripts_back_out_of_the_save() {
    let (root, mut library) = library_with_open_patch("undo-scripts");
    let mut state = lab_state();
    state.merged = Some(vec!["lab = { cost = 1 }".to_owned()]);
    let draft = AiDraft {
        script: "lab = { cost = 2 }".into(),
        notes: String::new(),
        scripts: vec![lab_script("MECR/lab_cost")],
        problem: None,
    };
    let _ = state.update(&mut library, Message::AiDone(Item::Object(0), 0, Ok(draft)));
    let _ = state.update(&mut library, Message::Undo);

    let _ = state.update(&mut library, Message::SaveMerge);

    let patch = library.patch.as_ref().unwrap();
    assert!(
        patch.read_file("common/inline_scripts/MECR/lab_cost.txt").is_err(),
        "the script the text no longer calls is not written"
    );
    assert_eq!(patch.get("common/buildings", "lab").unwrap().scripts, Vec::<String>::new());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn using_a_rejected_draft_without_scripts_keeps_the_scripts_an_earlier_merge_recorded() {
    let (root, mut library) = library_with_open_patch("rejected-scripts");
    library
        .save_merge_with_scripts("common/buildings", "lab", "lab = { cost = 1 }", Vec::new(), &[lab_script("MECR/earlier")])
        .unwrap();
    let mut state = lab_state();
    let mut answer = checked(Err("Missing additions from Mod B".into()));
    answer.merged.script = "lab = { cost = 2 }".into();
    let _ = state.update(&mut library, Message::AiDone(Item::Object(0), 0, Ok(ai_draft(answer))));
    let _ = state.update(&mut library, Message::UseAiAnyway);

    let (_, notice) = state.update(&mut library, Message::SaveMerge);

    assert!(matches!(notice, Some((_, false))), "saved without an error: {notice:?}");
    let patch = library.patch.as_ref().unwrap();
    assert_eq!(patch.get("common/buildings", "lab").unwrap().scripts, vec!["MECR/earlier".to_owned()]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn stop_ignoring_removes_only_the_conflicts_own_key() {
    let state = scanned_state();

    assert_eq!(state.ignore_key(Item::Object(1)).as_deref(), Some("object:events:e2"));
    assert_eq!(stop_ignoring(Why::Item), StopIgnoring::RemoveKey);
    assert_eq!(
        stop_ignoring(Why::Folder),
        StopIgnoring::UseFolderHeading,
        "the folder's key is the heading's to remove"
    );
    assert_eq!(stop_ignoring(Why::Rule(0)), StopIgnoring::EditRules);
    assert_eq!(stop_ignoring(Why::Dependencies), StopIgnoring::EditRules);
}

#[test]
fn ignoring_and_stopping_rebuild_the_queue_and_its_groups() {
    let mut state = scanned_state();
    let mut library = library_without_disk();
    state.rebuild(&library);
    assert_eq!(titles(&state), vec!["common/buildings", "events"]);

    library.settings.ignored.insert("objects-in:events".to_owned());
    state.rebuild(&library);
    assert_eq!(titles(&state), vec!["common/buildings"]);
    assert_eq!(state.ignored.get(&Item::Object(0)), Some(&Why::Folder));

    state.show_ignored = true;
    state.rebuild(&library);
    assert_eq!(titles(&state), vec!["common/buildings", "events"], "shown again while Show Ignored is on");

    library.settings.ignored.insert("object:events:e1".to_owned());
    state.rebuild(&library);
    assert_eq!(
        state.ignored.get(&Item::Object(0)),
        Some(&Why::Item),
        "its own key is the first thing that hides it"
    );
    library.settings.ignored.remove("object:events:e1");
    state.rebuild(&library);
    assert_eq!(
        state.ignored.get(&Item::Object(0)),
        Some(&Why::Folder),
        "with only the folder left, the row says so"
    );
}

#[test]
fn ignoring_the_open_conflict_moves_on_to_the_next_one_as_drawn() {
    let mut state = scanned_state();
    let mut library = library_without_disk();
    state.rebuild(&library);
    state.selected = Some(Item::Object(2));

    library.settings.ignored.insert("object:common/buildings:lab".to_owned());
    let _load = state.rebuild_advancing(&library);

    assert_eq!(
        state.selected,
        Some(Item::Object(0)),
        "the lab was drawn first; the next one after it wraps to e1"
    );
}

#[test]
fn a_rescan_closes_the_folder_menu_and_rebuilds_the_labels() {
    let mut state = scanned_state();
    let mut library = library_without_disk();
    state.folder_menu = Some("objects-in:events".to_owned());
    let rescanned = Arc::new(analysis_in_folders(&[("events", "e9", &[0, 1])], &[]));

    let _ = state.update(&mut library, Message::Scanned(rescanned, None));

    assert_eq!(state.folder_menu, None);
    assert_eq!(titles(&state), vec!["events"]);
    assert_eq!(state.labels[&Item::Object(0)].mods, "Alpha, Beta");
}

#[test]
fn swapping_the_patch_for_another_with_as_many_merges_changes_the_standings() {
    let mut state = scanned_state();
    let mut library = library_without_disk();
    state.rebuild(&library);
    let root = std::env::temp_dir().join(format!("drukhal-standing-{}", std::process::id()));
    let user = root.join("user");
    std::fs::create_dir_all(user.join("mod")).unwrap();
    let target = patch::Target::new("drukhal_patch_test", "Test");
    let mut first = patch::Patch::open(&user, &target).unwrap();
    first.save(&user, None, "events", "e1", "x = 1", vec![]).unwrap();
    library.patch = Some(first);
    assert_eq!(state.standings(&library)[&Item::Object(0)], Status::Done);

    let mut other = patch::Patch::open(&user, &target).unwrap();
    other.remove("events", "e1").unwrap();
    other.save(&user, None, "events", "e2", "x = 1", vec![]).unwrap();
    library.patch = Some(other);

    let standing = state.standings(&library);
    assert_eq!((standing[&Item::Object(0)], standing[&Item::Object(1)]), (Status::NeedsMerge, Status::Done));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_search_closes_the_folder_menu() {
    let mut state = scanned_state();
    state.folder_menu = Some("objects-in:events".to_owned());

    let _ = state.update(&mut library_without_disk(), Message::Search("lab".into()));

    assert_eq!(state.folder_menu, None);
}

#[test]
fn a_row_says_which_mods_and_where_the_conflict_stands() {
    let label = RowLabel {
        mods: "Alpha, Beta".into(),
        winner: Some("Beta".into()),
        hover: String::new(),
    };

    assert_eq!(subtitle(&label, Status::NeedsMerge, None), "Alpha, Beta · Beta wins");
    assert_eq!(subtitle(&label, Status::Simple, None), "Alpha, Beta · simple, no AI needed");
    assert_eq!(subtitle(&label, Status::Stale, None), "Alpha, Beta · merge out of date");
    assert_eq!(subtitle(&label, Status::Changed, None), "Alpha, Beta · changed since ignored");
    assert_eq!(subtitle(&label, Status::Done, None), "Alpha, Beta · saved to patch");
    assert_eq!(subtitle(&label, Status::Ignored, Some(Why::Rule(2))), "Alpha, Beta · ignored by rule 3");
    assert_eq!(subtitle(&label, Status::Ignored, Some(Why::Item)), "Alpha, Beta · ignored");
}

#[test]
fn row_labels_name_the_mods_and_the_winner() {
    let labels = describe(&analysis_of(&[("one", &[0, 1, 2])], &[("gfx/x.dds", &[1, 2])]));

    assert_eq!(labels[&Item::Object(0)].mods, "Alpha, Beta, Gamma");
    assert_eq!(labels[&Item::File(0)].mods, "Beta, Gamma");
    assert_eq!(labels[&Item::File(0)].winner.as_deref(), Some("Gamma"), "the mod that loads last wins a file");
}

#[test]
fn ignore_rules_changes_reset_newly_non_ignored_hidden_conflicts() {
    let mut state = scanned_state();
    let mut library = library_without_disk();
    library.settings.ignored.insert("objects-in:events".to_owned());
    library.settings.ignored.insert("object:common/buildings:lab".to_owned());
    state.rebuild(&library);
    assert!(titles(&state).is_empty());

    let _ = state.update(&mut library, Message::OpenRules);
    let _ = state.update(
        &mut library,
        Message::IgnoreRules(crate::ignore_rules_view::Message::Edit(iced::widget::text_editor::Action::Edit(
            iced::widget::text_editor::Edit::Paste(Arc::new("!events/**".into())),
        ))),
    );
    let _ = state.update(&mut library, Message::IgnoreRules(crate::ignore_rules_view::Message::Save));

    assert!(
        !library.settings.ignored.contains("objects-in:events"),
        "a negated rule resets the matching hidden folder"
    );
    assert!(
        library.settings.ignored.contains("object:common/buildings:lab"),
        "unrelated hidden conflicts stay ignored"
    );
    assert_eq!(titles(&state), vec!["events"]);
}

#[test]
fn restore_all_ignored_clears_keys_and_rules_and_rebuilds_queue() {
    let mut state = scanned_state();
    let mut library = library_without_disk();
    library.settings.ignored.insert("object:events:e1".to_owned());
    library.settings.ignore_rules = "common/buildings/**".to_owned();
    state.rebuild(&library);
    assert_eq!(state.ignored.len(), 2);

    let _ = state.update(&mut library, Message::RestoreAllIgnored);

    assert!(library.settings.ignored.is_empty());
    assert!(library.settings.ignore_rules.is_empty());
    assert!(state.ignored.is_empty());
    assert_eq!(titles(&state), vec!["common/buildings", "events"]);
}

fn write_test_mod(root: &std::path::Path, files: &[(&str, &[u8])]) {
    for (rel, bytes) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}

fn disk_analysis(roots: &[(&str, &str, PathBuf)]) -> Analysis {
    let inputs: Vec<conflicts::ModInput> = roots
        .iter()
        .map(|(_, _, dir)| conflicts::ModInput {
            root: Some(dir.clone()),
            replace_path: Vec::new(),
        })
        .collect();
    let report = conflicts::analyze_cached(&inputs, None, &mut drukhal_core::merge::scan_cache::ScanCache::default());
    Analysis {
        revision: 0,
        names: roots.iter().map(|(_, n, _)| (*n).to_owned()).collect(),
        ids: roots.iter().map(|(id, _, _)| (*id).to_owned()).collect(),
        roots: roots.iter().map(|(_, _, dir)| Some(dir.clone())).collect(),
        report,
        simple: HashMap::new(),
        depends_on: vec![BTreeSet::new(); roots.len()],
        vanilla_fios: Vec::new(),
        seconds: 0.0,
    }
}

#[test]
fn ignored_file_conflict_resurfaces_on_mod_update_and_can_be_reignored() {
    let (root, mut library) = library_with_open_patch("ignored-file-update");
    library.settings_path = root.join("settings.json");
    library.collections_path = root.join("collections.json");
    let mod_a = root.join("mod_a");
    let mod_b = root.join("mod_b");
    write_test_mod(&mod_a, &[("gfx/icon.dds", b"\x00\x01A")]);
    write_test_mod(&mod_b, &[("gfx/icon.dds", b"\x00\x01B")]);
    let mods = [("mod/a.mod", "Alpha", mod_a.clone()), ("mod/b.mod", "Beta", mod_b.clone())];

    let mut state = State::new();
    let _ = state.update(&mut library, Message::Scanned(Arc::new(disk_analysis(&mods)), None));
    assert_eq!(state.queue, vec![Item::File(0)]);

    // Ignore just this file via the ignore sheet.
    let _ = state.update(&mut library, Message::OpenIgnore);
    let _ = state.update(&mut library, Message::ConfirmIgnore);
    let key = scan::file_key("gfx/icon.dds");
    assert!(library.settings.ignored.contains(&key));
    assert_eq!(library.settings.ignored_prints.get(&key).map(Vec::len), Some(2));
    assert!(state.queue.is_empty());
    assert!(state.ignored.contains_key(&Item::File(0)));

    // Rescan without changes: still ignored.
    let _ = state.update(&mut library, Message::Scanned(Arc::new(disk_analysis(&mods)), None));
    assert!(state.queue.is_empty());
    assert!(state.changed_ignored.is_empty());

    // Update Mod B's copy of the ignored file and rescan.
    write_test_mod(&mod_b, &[("gfx/icon.dds", b"\x00\x01B-updated")]);
    let _ = state.update(&mut library, Message::Scanned(Arc::new(disk_analysis(&mods)), None));
    assert_eq!(state.queue, vec![Item::File(0)]);
    assert!(!state.ignored.contains_key(&Item::File(0)));
    assert_eq!(state.changed_ignored.get(&Item::File(0)), Some(&vec!["Beta changed it".to_owned()]));
    let standing = state.standings(&library);
    assert_eq!(standing.get(&Item::File(0)), Some(&Status::Changed));
    assert_eq!(state.progress(&standing), (1, 0), "updated ignored conflict counts as open");
    assert_eq!(state.first_open(&library), Some(Item::File(0)));

    // NextChangedIgnored clears filters and selects the updated item.
    state.filter = Filter::Done;
    state.mod_filter = Some("other".into());
    state.search = "unrelated".into();
    state.selected = None;
    let _ = state.update(&mut library, Message::NextChangedIgnored);
    assert_eq!(state.filter, Filter::All);
    assert_eq!(state.mod_filter, None);
    assert!(state.search.is_empty());
    assert_eq!(state.selected, Some(Item::File(0)));

    // Clicking Ignore again updates stored prints and hides it again.
    let _ = state.update(&mut library, Message::Reignore(Item::File(0)));
    assert!(library.settings.ignored.contains(&key));
    assert!(state.queue.is_empty());
    assert!(state.changed_ignored.is_empty());
    assert!(state.ignored.contains_key(&Item::File(0)));

    // Subsequent rescan without changes stays hidden.
    let _ = state.update(&mut library, Message::Scanned(Arc::new(disk_analysis(&mods)), None));
    assert!(state.queue.is_empty());

    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn ignored_object_conflict_resurfaces_and_clears_ignore_when_merged() {
    let (root, mut library) = library_with_open_patch("ignored-obj-update");
    library.settings_path = root.join("settings.json");
    library.collections_path = root.join("collections.json");
    let mod_a = root.join("mod_a");
    let mod_b = root.join("mod_b");
    write_test_mod(&mod_a, &[("common/buildings/01.txt", b"lab = {\n\tcost = 10\n}\n")]);
    write_test_mod(&mod_b, &[("common/buildings/02.txt", b"lab = {\n\tcost = 20\n}\n")]);
    let mods = [("mod/a.mod", "Alpha", mod_a.clone()), ("mod/b.mod", "Beta", mod_b.clone())];
    let patch_mod = library.state.mods.remove(0);
    let make_mod = |id: &str, name: &str, dir: PathBuf| drukhal_core::mods::Mod {
        id: id.to_owned(),
        descriptor: drukhal_core::mods::Descriptor {
            name: name.to_owned(),
            ..Default::default()
        },
        content: Some(dir),
        source: drukhal_core::mods::Source::Local,
        load_position: None,
        error: None,
        steam: None,
        requires: Vec::new(),
    };
    library.state = drukhal_core::load_order_state::State::new(vec![
        make_mod("mod/a.mod", "Alpha", mod_a.clone()),
        make_mod("mod/b.mod", "Beta", mod_b.clone()),
        patch_mod,
    ]);
    library.state.set_enabled_many(&[0, 1, 2], true);

    let mut state = State::new();
    let _ = state.update(&mut library, Message::Scanned(Arc::new(disk_analysis(&mods)), None));
    let _ = state.update(&mut library, Message::OpenIgnore);
    let _ = state.update(&mut library, Message::ConfirmIgnore);
    let key = scan::object_key("common/buildings", "lab");
    assert!(library.settings.ignored.contains(&key));
    assert!(state.queue.is_empty());

    // Update Mod A's lab object -> resurfaces.
    write_test_mod(&mod_a, &[("common/buildings/01.txt", b"lab = {\n\tcost = 15\n}\n")]);
    let _ = state.update(&mut library, Message::Scanned(Arc::new(disk_analysis(&mods)), None));
    assert_eq!(state.queue, vec![Item::Object(0)]);
    assert_eq!(state.status(&library, Item::Object(0)), Status::Changed);
    assert_eq!(state.changed_ignored.get(&Item::Object(0)), Some(&vec!["Alpha changed it".to_owned()]));

    // Resolving and saving a merge clears the stale ignore entry and marks it Done.
    state.selected = Some(Item::Object(0));
    state.versions = Some(Arc::new(load_versions(state.analysis.as_ref().unwrap(), 0, None)));
    state.merged = Some(vec!["lab = {\n\tcost = 15\n\tbuild_time = 90\n}".to_owned()]);
    let (_, notice) = state.update(&mut library, Message::SaveMerge);
    assert!(matches!(notice, Some((_, false))), "saved cleanly: {notice:?}");
    assert!(!library.settings.ignored.contains(&key));
    assert!(!library.settings.ignored_prints.contains_key(&key));
    assert!(state.changed_ignored.is_empty());
    assert_eq!(state.status(&library, Item::Object(0)), Status::Done);

    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn legacy_ignored_key_without_prints_is_seeded_then_tracks_updates() {
    let (root, mut library) = library_with_open_patch("legacy-seed");
    library.settings_path = root.join("settings.json");
    library.collections_path = root.join("collections.json");
    let mod_a = root.join("mod_a");
    let mod_b = root.join("mod_b");
    write_test_mod(&mod_a, &[("gfx/banner.dds", b"v1-a")]);
    write_test_mod(&mod_b, &[("gfx/banner.dds", b"v1-b")]);
    let mods = [("mod/a.mod", "Alpha", mod_a.clone()), ("mod/b.mod", "Beta", mod_b.clone())];

    let key = scan::file_key("gfx/banner.dds");
    library.settings.ignored.insert(key.clone());
    assert!(!library.settings.ignored_prints.contains_key(&key));

    // First scan seeds baseline silently without surfacing it.
    let mut state = State::new();
    let _ = state.update(&mut library, Message::Scanned(Arc::new(disk_analysis(&mods)), None));
    assert_eq!(library.settings.ignored_prints.get(&key).map(Vec::len), Some(2));
    assert!(state.queue.is_empty());
    assert!(state.changed_ignored.is_empty());

    // Subsequent update touches the file -> now it resurfaces!
    write_test_mod(&mod_a, &[("gfx/banner.dds", b"v2-a")]);
    let _ = state.update(&mut library, Message::Scanned(Arc::new(disk_analysis(&mods)), None));
    assert_eq!(state.queue, vec![Item::File(0)]);
    assert_eq!(state.changed_ignored.get(&Item::File(0)), Some(&vec!["Alpha changed it".to_owned()]));

    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn change_from_block_and_block_from_change_round_trip_with_shifted_lines() {
    let mut merge_lines: Vec<String> = (0..7).map(|i| format!("line_{i}")).collect();
    merge_lines.push("target_merge".to_owned());
    merge_lines.push("tail_line".to_owned());

    let mut source_lines: Vec<String> = (0..12).map(|i| format!("extra_{i}")).collect();
    source_lines.extend((0..7).map(|i| format!("line_{i}")));
    source_lines.push("target_left".to_owned());
    source_lines.push("tail_line".to_owned());

    let versions = two_versions(&source_lines.join("\n"), &merge_lines.join("\n"));
    let mut library = library_without_disk();
    let mut state = State::new();
    state.selected = Some(Item::Object(0));
    let _ = state.update(&mut library, Message::Loaded(Arc::new(versions)));
    let second_block = Block { version: 0, hunk: 1 };
    let mapped_change = state.change_from_block(second_block);
    assert_eq!(mapped_change, Some(Change { version: 0, hunk: 1 }));
    assert_eq!(state.block_from_change(Change { version: 0, hunk: 1 }), Some(second_block));
}

#[test]
fn inline_hunk_action_applies_source_hunk_respecting_folds() {
    let left = "k = {\n\ta = 1\n\tb = 2\n\tc = 3\n\td = 4\n\te = 5\n\tx = 99\n}\n";
    let right = "k = {\n\ta = 1\n\tb = 2\n\tc = 3\n\td = 4\n\te = 5\n\tx = 10\n}\n";
    let versions = two_versions(left, right);
    let mut library = library_without_disk();
    let mut state = State::new();
    state.selected = Some(Item::Object(0));
    let _ = state.update(&mut library, Message::Loaded(Arc::new(versions)));
    state.fold = true;
    state.refresh_folds();

    // Find the logical line containing `x = 99` and map it to its shown line under folding.
    let logical_x = 6usize;
    let shown_x = state.shown_line(0, logical_x);
    let _ = state.update(&mut library, Message::InlineHunkAction(0, shown_x));

    assert!(state.merge_lines().iter().any(|l| l.trim() == "x = 99"));
}

#[test]
fn diff_layout_mode_expands_when_width_fits_all_panes() {
    // 1320px window with 280px open queue leaves ~910px -> Focused 1A
    assert_eq!(diff_layout_mode(910.0, 2, false), DiffLayoutMode::Focused);
    // Collapsing queue (~1148px) or wide window -> Expanded 1B
    assert_eq!(diff_layout_mode(1148.0, 2, false), DiffLayoutMode::Expanded);
    assert_eq!(diff_layout_mode(1500.0, 2, false), DiffLayoutMode::Expanded);
    // 3 mods needs wider monitor to expand cleanly
    assert_eq!(diff_layout_mode(1148.0, 3, false), DiffLayoutMode::Focused);
    assert_eq!(diff_layout_mode(1420.0, 3, false), DiffLayoutMode::Expanded);
    // Base game column pushes threshold appropriately
    assert_eq!(diff_layout_mode(1148.0, 2, true), DiffLayoutMode::Focused);
    assert_eq!(diff_layout_mode(1400.0, 2, true), DiffLayoutMode::Expanded);
}

#[test]
fn draft_origins_attribute_winner_other_mod_and_manual_edits() {
    let mod_a = "head = 1\nfrom_a = 10\ntail = 1";
    let mod_b = "head = 1\nfrom_b = 20\ntail = 1"; // Winner
    let versions = two_versions(mod_a, mod_b);
    let merge = "head = 1\nfrom_a = 10\nfrom_b = 20\nhand_edit = 42\ntail = 1";
    let draft = compute_pane_data(&versions, editable_version(&versions), merge, Compare::Merge, false);

    assert_eq!(
        draft.draft_origins,
        vec![
            DraftOrigin::Unchanged, // head = 1
            DraftOrigin::OtherMod,  // from_a = 10
            DraftOrigin::Winner,    // from_b = 20
            DraftOrigin::Edited,    // hand_edit = 42
            DraftOrigin::Unchanged, // tail = 1
        ]
    );
    let tints = line_tints(&draft, false, 0..0);
    assert_eq!(
        tints,
        vec![
            LineTint::Plain,
            LineTint::MergedAddition,
            LineTint::Plain,
            LineTint::ManualEdit,
            LineTint::Plain,
        ]
    );
}

#[test]
fn vanilla_fios_sheet_opens_and_closes() {
    let mut library = library_without_disk();
    let mut state = State::new();
    assert!(!state.has_sheet());

    let _ = state.update(&mut library, Message::OpenVanillaFios);
    assert!(state.vanilla_fios_open);
    assert!(state.has_sheet());

    let _ = state.update(&mut library, Message::CloseVanillaFios);
    assert!(!state.vanilla_fios_open);
    assert!(!state.has_sheet());

    let _ = state.update(&mut library, Message::OpenVanillaFios);
    assert!(state.has_sheet());
    let _ = state.update(&mut library, Message::CloseSheet);
    assert!(!state.vanilla_fios_open);
    assert!(!state.has_sheet());
}

#[test]
fn fix_vanilla_fios_validates_saves_sort_first_and_marks_single_source_override() {
    let (root, mut library) = library_with_open_patch("vanilla-fios-fix");
    let game = root.join("game");
    let mod_late = root.join("mod_late");
    write_test_mod(&game, &[("events/00_base.txt", b"namespace = v\ncountry_event = { id = v.1 }\n")]);
    write_test_mod(
        &mod_late,
        &[("events/zz_late.txt", b"namespace = v\ncountry_event = { id = v.1 hide_window = yes }\n")],
    );
    library.game = Some(drukhal_core::paradox::game::GameInstall {
        dir: game.clone(),
        exe: game.join("stellaris"),
        args: Vec::new(),
        version: Some("v4.3.0".into()),
        display_version: None,
    });

    let mut analysis = disk_analysis(&[("mod/late.mod", "Late Mod", mod_late.clone())]);
    analysis.vanilla_fios = drukhal_core::merge::vanilla_fios::find(&analysis.report, &analysis.ids, &analysis.names, &game);
    assert_eq!(analysis.vanilla_fios.len(), 1);

    let mut state = State::new();
    let _ = state.update(&mut library, Message::Scanned(Arc::new(analysis), None));
    let (_, notice) = state.update(&mut library, Message::FixVanillaFios(0));
    assert!(notice.as_ref().is_some_and(|(_, is_err)| !is_err), "unexpected notice: {notice:?}");
    assert!(library.merged("events", "v.1"));

    let patch = library.patch.as_ref().unwrap();
    let saved = patch.get("events", "v.1").expect("merge saved in patch");
    assert_eq!(saved.file, "events/!!!!!!_drukhal_v.1.txt");
    assert!(saved.prints.iter().any(|p| p.mod_id == patch::VANILLA && p.file == "events/00_base.txt"));
    assert!(saved.prints.iter().any(|p| p.mod_id == "mod/late.mod" && p.file == "events/zz_late.txt"));

    let patch_root = patch.target().root(&library.user_dir);
    let ctx = patch::ValidationContext {
        roots: Some([("mod/late.mod".to_owned(), mod_late), (patch::VANILLA.to_owned(), game)].into()),
        load_order: Some(vec!["mod/late.mod".to_owned()]),
        extra_definitions: None,
    };
    let report = patch::validate_dir_with_context(&patch_root, &ctx).unwrap();
    assert!(!report.has_structural_errors(), "unexpected structural errors: {report:?}");
    assert!(report.stale_prints.is_empty(), "unexpected stale prints: {:?}", report.stale_prints);
    assert!(report.redundant_merges.is_empty(), "unexpected redundant merges: {:?}", report.redundant_merges);
    assert!(
        report.findings.iter().any(|f| f.kind == patch::FindingKind::SingleSourceOverride),
        "expected SingleSourceOverride finding, got: {:?}",
        report.findings
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn fix_all_vanilla_fios_saves_multiple_and_skips_already_merged() {
    let (root, mut library) = library_with_open_patch("vanilla-fios-fix-all");
    let game = root.join("game");
    let mod_late = root.join("mod_late");
    write_test_mod(
        &game,
        &[(
            "events/00_base.txt",
            b"namespace = v\ncountry_event = { id = v.1 }\ncountry_event = { id = v.2 }\ncountry_event = { id = v.3 }\n",
        )],
    );
    write_test_mod(
        &mod_late,
        &[(
            "events/zz_late.txt",
            b"namespace = v\ncountry_event = { id = v.1 hide_window = yes }\ncountry_event = { id = v.2 hide_window = yes }\ncountry_event = { id = v.3 hide_window = yes }\n",
        )],
    );
    library.game = Some(drukhal_core::paradox::game::GameInstall {
        dir: game.clone(),
        exe: game.join("stellaris"),
        args: Vec::new(),
        version: Some("v4.3.0".into()),
        display_version: None,
    });

    // Pre-save v.1 with distinct content so FixAll must skip it rather than overwrite it.
    let pre_saved = "country_event = { id = v.1 is_triggered_only = yes }";
    library.save_merge("events", "v.1", pre_saved, Vec::new()).unwrap();

    let mut analysis = disk_analysis(&[("mod/late.mod", "Late Mod", mod_late)]);
    analysis.vanilla_fios = drukhal_core::merge::vanilla_fios::find(&analysis.report, &analysis.ids, &analysis.names, &game);
    assert_eq!(analysis.vanilla_fios.len(), 3);

    let mut state = State::new();
    let _ = state.update(&mut library, Message::Scanned(Arc::new(analysis), None));
    let (_, notice) = state.update(&mut library, Message::FixAllVanillaFios);
    assert!(
        notice.as_ref().is_some_and(|(msg, is_err)| !is_err && msg.contains('2')),
        "unexpected notice: {notice:?}"
    );
    assert!(state.patch_undo_available);
    assert!(library.merged("events", "v.1"));
    assert!(library.merged("events", "v.2"));
    assert!(library.merged("events", "v.3"));
    let patch = library.patch.as_ref().unwrap();
    assert_eq!(patch.get("events", "v.1").unwrap().script, pre_saved);
    assert_eq!(patch.get("events", "v.2").unwrap().file, "events/!!!!!!_drukhal_v.2.txt");
    assert_eq!(patch.get("events", "v.3").unwrap().file, "events/!!!!!!_drukhal_v.3.txt");
    let _ = std::fs::remove_dir_all(&root);
}
