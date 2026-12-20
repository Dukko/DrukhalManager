//! Pieces the Conflicts tools share: the stand-in for an empty list, the
//! tinted banner a tool explains itself with, small notes, and a read-only
//! code pane with line numbers. Everything here is UI only; the tools in
//! `behind_view`, `order_check_view` and `script_check_view` use it.

use drukhal_core::diff::Diff;
use drukhal_core::merge::ai;
use iced::widget::{button, column, container, row, scrollable, space, text};
use iced::{Background, Color, Element, Fill};

use crate::code_editor;
use crate::palette::{Palette, Rgb};
use crate::style::{MONO, alpha, c, card as card_style, ghost, icon, icons, pill, surface};

/// A tool with nothing to show yet, or nothing to do.
pub fn placeholder<'a, Message: 'a>(p: &'a Palette, title: String, about: String) -> Element<'a, Message> {
    container(column![text(title).size(20), text(about).size(13).color(c(p.muted))].spacing(8).max_width(720))
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| card_style(p))
        .into()
}

/// What a tool is for, tinted with `tone`.
pub fn banner<'a, Message: 'a>(p: &'a Palette, message: String, tone: Rgb) -> Element<'a, Message> {
    container(row![icon(icons::INFO, 20, tone), text(message).size(13)].spacing(12).align_y(iced::Center))
        .padding([14, 16])
        .width(Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(alpha(tone, 0.14))),
            ..surface(p.container, p.on_window, 28.0)
        })
        .into()
}

/// One line under a heading: a coloured bar and the message.
pub fn note<'a, Message: 'a>(p: &'a Palette, message: String, tone: Rgb) -> Element<'a, Message> {
    row![
        container(space()).width(3).height(28).style(move |_| surface(tone, tone, 2.0)),
        text(message).size(13).color(c(if tone == p.error { p.error } else { p.on_window })),
    ]
    .spacing(10)
    .align_y(iced::Center)
    .into()
}

/// A read-only script, with line numbers, scrolling both ways. `height` is
/// usually `Fill`; a narrower reference pane can pass a portion.
pub fn code_pane<'a, Message: 'a>(p: &'a Palette, title: String, subtitle: String, contents: &'a str, height: iced::Length) -> Element<'a, Message> {
    let lines = contents.lines().enumerate().map(|(n, line)| {
        row![
            text(format!("{:>4}", n + 1)).font(MONO).size(11).color(alpha(p.muted, 0.7)),
            text(line.replace('\t', "    "))
                .font(MONO)
                .size(12.5)
                .wrapping(iced::widget::text::Wrapping::None),
        ]
        .spacing(10)
        .into()
    });
    let body = scrollable(container(column(lines).spacing(2)).padding([8, 10]))
        .direction(scrollable::Direction::Both {
            vertical: scrollable::Scrollbar::default(),
            horizontal: scrollable::Scrollbar::default(),
        })
        .width(Fill)
        .height(Fill);
    container(
        column![
            column![text(title).size(14), text(subtitle).font(MONO).size(11).color(c(p.muted))].spacing(2),
            container(body).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 16.0)),
        ]
        .spacing(10),
    )
    .padding(16)
    .width(Fill)
    .height(height)
    .style(move |_| card_style(p))
    .into()
}

/// A card that holds one row of a list.
pub fn card<'a, Message: 'a>(p: &'a Palette, content: Element<'a, Message>) -> Element<'a, Message> {
    container(content)
        .padding([14, 20])
        .width(Fill)
        .style(move |_| surface(p.container, p.on_window, 28.0))
        .into()
}

/// Longest thought the collapsed reasoning header previews.
const HEADER_CHARS: usize = 160;
const MAX_THINKING_BYTES: usize = 200_000;
const MAX_OUTPUT_BYTES: usize = 100_000;

/// Live streamed AI thinking and output for a tool panel, with collapse and
/// auto-scroll tracking.
#[derive(Debug, Clone, Default)]
pub struct AiThinking {
    pub thinking: String,
    pub output: String,
    pub expanded: bool,
    pub detached: bool,
    pub run: u64,
}

impl AiThinking {
    /// Starts a new run, clearing previous text and returning the new run ID.
    pub fn start(&mut self) -> u64 {
        self.run = self.run.wrapping_add(1);
        self.thinking.clear();
        self.output.clear();
        self.detached = false;
        self.run
    }

    /// Clears streamed text and bumps the run ID so in-flight chunks are
    /// ignored.
    pub fn clear(&mut self) {
        self.run = self.run.wrapping_add(1);
        self.thinking.clear();
        self.output.clear();
        self.expanded = false;
        self.detached = false;
    }

    /// Folds a streamed progress chunk in. Thinking after an answer means the
    /// model was asked to retry, so the rejected answer is dropped.
    pub fn push(&mut self, progress: ai::Progress) {
        match progress {
            ai::Progress::Thinking(text) => {
                if !self.output.is_empty() {
                    self.output.clear();
                }
                append_capped(&mut self.thinking, &text, MAX_THINKING_BYTES);
            }
            ai::Progress::Output(text) => append_capped(&mut self.output, &text, MAX_OUTPUT_BYTES),
        }
    }

    pub fn words(&self) -> usize {
        self.thinking.split_whitespace().count()
    }

    /// The latest non-empty trimmed line, truncated for the collapsed header.
    pub fn latest(&self) -> String {
        self.thinking
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| truncate_chars(line, HEADER_CHARS))
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.thinking.is_empty() && self.output.is_empty()
    }
}

fn append_capped(buf: &mut String, chunk: &str, max_bytes: usize) {
    buf.push_str(chunk);
    if buf.len() <= max_bytes {
        return;
    }
    let excess = buf.len() - max_bytes;
    let mut cut = excess.min(buf.len());
    while cut < buf.len() && !buf.is_char_boundary(cut) {
        cut += 1;
    }
    buf.drain(..cut);
}

fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.to_owned(),
    }
}

/// The model's JSON answer with its string escapes shown as they read. Only
/// for display: a trailing lone backslash and unknown escapes are kept as is.
pub fn readable_answer(raw: &str) -> String {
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
            Some(_) | None => {
                out.push('\\');
                continue;
            }
        }
        chars.next();
    }
    out
}

pub fn at_end(offset: f32, viewport: f32, content: f32) -> bool {
    content <= viewport || offset + viewport + 16.0 >= content
}

pub fn snap_to_end<Message>(id: iced::widget::Id) -> iced::Task<Message> {
    iced::widget::operation::snap_to_end(id)
}

/// Collapsible reasoning panel shared by AI tools. Collapsed it previews the
/// latest thought; expanded it streams reasoning and answer preview.
#[allow(clippy::too_many_arguments)]
pub fn reasoning_pane<'a, Message: Clone + 'a>(
    p: &'a Palette,
    state: &'a AiThinking,
    running: bool,
    stopping: bool,
    scroll_id: iced::widget::Id,
    done_label: String,
    on_toggle: Message,
    on_stop: Option<Message>,
    on_scroll: impl Fn(bool) -> Message + 'a,
) -> Option<Element<'a, Message>> {
    if !running && state.is_empty() {
        return None;
    }
    let latest = state.latest();
    let title = if running {
        if state.thinking.is_empty() {
            t!("Waiting for the model…")
        } else {
            tf!("Thinking: {thought}", thought = latest.as_str())
        }
    } else if state.output.is_empty() {
        tnf!("Reasoning ({count} word)", "Reasoning ({count} words)", count = state.words())
    } else {
        done_label
    };
    let caret = if state.expanded { icons::DOWN_ARROW } else { icons::NEXT };
    let mut head = row![
        button(
            row![
                icon(caret, 14, p.muted),
                text(title).size(12).width(Fill).wrapping(iced::widget::text::Wrapping::None)
            ]
            .spacing(8)
            .align_y(iced::Center)
        )
        .padding([8, 10])
        .on_press(on_toggle)
        .style(move |_, s| ghost(p.on_window, s)),
    ]
    .spacing(8)
    .align_y(iced::Center);
    if running && let Some(stop_msg) = on_stop {
        let label = if stopping { t!("Stopping…") } else { t!("Stop") };
        head = head.push(
            button(text(label).size(12).color(c(p.on_warning)))
                .padding([6, 12])
                .on_press_maybe((!stopping).then_some(stop_msg))
                .style(move |_, s| pill(p.warning, p.on_warning, s)),
        );
    }
    let mut body = column![head].spacing(6);
    if state.expanded {
        let mut view = column![text(state.thinking.as_str()).size(12).color(c(p.muted))].spacing(8);
        if !state.output.is_empty() {
            view = view.push(
                column![
                    text(t!("The model's answer")).size(12),
                    text(readable_answer(&state.output)).size(12).font(MONO)
                ]
                .spacing(4),
            );
        }
        body = body.push(
            container(
                scrollable(view)
                    .id(scroll_id)
                    .on_scroll(move |viewport| on_scroll(at_end(viewport.absolute_offset().y, viewport.bounds().height, viewport.content_bounds().height)))
                    .height(180)
                    .width(Fill),
            )
            .padding([8, 10])
            .width(Fill)
            .style(move |_| surface(p.window, p.on_window, 12.0)),
        );
    } else if running && state.thinking.is_empty() {
        body = body.push(text(t!("What the model is thinking will appear here.")).size(11).color(c(p.muted)));
    }
    Some(container(body).padding([8, 12]).width(Fill).style(move |_| card_style(p)).into())
}

/// Computes inline hunk pills (`+ Add` / `⇄ Use`) on the read-only source side
/// of a `diff::lines(editable_text, source_text, true)`.
pub fn diff_inline_actions(diff: &Diff, source_lines: usize, p: &Palette) -> Vec<Option<code_editor::InlineAction>> {
    let mut actions = vec![None; source_lines];
    for h in &diff.hunks {
        if h.right.is_empty() || h.right.start >= source_lines {
            continue;
        }
        let action = if h.left.is_empty() {
            code_editor::InlineAction {
                label: t!("+ Add"),
                bg: c(p.container_high.mix(p.success, 0.24)),
                fg: c(p.success),
                border: c(p.container_high.mix(p.success, 0.55)),
            }
        } else {
            code_editor::InlineAction {
                label: t!("⇄ Use"),
                bg: c(p.container_high.mix(p.accent, 0.24)),
                fg: c(p.accent),
                border: c(p.container_high.mix(p.accent, 0.55)),
            }
        };
        actions[h.right.start] = Some(action);
    }
    actions
}

/// Computes per-line background tints for one side of a 2-pane diff.
pub fn diff_line_backgrounds(diff: &Diff, lines: usize, right: bool, lit_hunk: Option<usize>, p: &Palette) -> Vec<Option<Color>> {
    let mut out = vec![None; lines];
    for (n, hunk) in diff.hunks.iter().enumerate() {
        let range = if right { &hunk.right } else { &hunk.left };
        let tint = if Some(n) == lit_hunk { alpha(p.warning, 0.28) } else { alpha(p.error, 0.16) };
        for line in range.clone().filter(|&line| line < lines) {
            out[line] = Some(tint);
        }
    }
    out
}

/// Computes per-line gutter accent bars for one side of a 2-pane diff.
pub fn diff_gutter_bars(diff: &Diff, lines: usize, right: bool, lit_hunk: Option<usize>, p: &Palette) -> Vec<Option<Color>> {
    let mut out = vec![None; lines];
    for (n, hunk) in diff.hunks.iter().enumerate() {
        let range = if right { &hunk.right } else { &hunk.left };
        let bar = if Some(n) == lit_hunk { c(p.warning) } else { alpha(p.error, 0.85) };
        for line in range.clone().filter(|&line| line < lines) {
            out[line] = Some(bar);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use drukhal_core::diff;

    #[test]
    fn ai_thinking_push_drops_rejected_output_caps_utf8_and_reads_latest() {
        let mut state = AiThinking::default();
        let run = state.start();
        assert_eq!(run, 1);

        state.push(ai::Progress::Output("rejected json".into()));
        state.push(ai::Progress::Thinking("first thought\n\n  second thought  \n".into()));
        assert!(state.output.is_empty());
        assert_eq!(state.latest(), "second thought");

        let filler = "ä".repeat(MAX_THINKING_BYTES);
        state.push(ai::Progress::Thinking(filler));
        assert!(state.thinking.len() <= MAX_THINKING_BYTES);

        state.clear();
        assert!(state.is_empty());
        assert_ne!(state.run, run);
    }

    #[test]
    fn readable_answer_decodes_json_escapes() {
        assert_eq!(readable_answer(r#"a\nb\tc\"d\\e\"#), "a\nb\tc\"d\\e\\");
    }

    #[test]
    fn diff_inline_actions_labels_additions_and_modifications_and_skips_deletions() {
        let p = Palette::default();
        let editable = "a\nb_edit\nc\nd_only_left\n";
        let source = "a\nb_mod\nc\nnew_right\n";
        let d = diff::lines(editable, source, true);
        let source_without_trailing = "a\nb_mod\nc\n";
        let d_add = diff::lines("a\nc\n", source_without_trailing, true);

        let mod_actions = diff_inline_actions(&d, 4, &p);
        assert!(mod_actions[0].is_none());
        assert_eq!(mod_actions[1].as_ref().map(|a| a.label.as_str()), Some("⇄ Use"));

        let add_actions = diff_inline_actions(&d_add, 3, &p);
        assert_eq!(add_actions[1].as_ref().map(|a| a.label.as_str()), Some("+ Add"));

        let del_only = diff::lines("a\nextra\nb\n", "a\nb\n", true);
        let del_actions = diff_inline_actions(&del_only, 2, &p);
        assert!(del_actions.into_iter().all(|a| a.is_none()));

        let bars = diff_gutter_bars(&d, 4, true, Some(0), &p);
        assert_eq!(bars[1], Some(c(p.warning)));
    }
}
