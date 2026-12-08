//! Clausewitz / Paradox script syntax highlighter for `code_editor`.

use std::ops::Range;

use iced::Color;
use iced::advanced::text::highlighter::{self, Highlighter};

use crate::palette::{Palette, Rgb};
use crate::style::c;

#[derive(Debug, Clone, PartialEq)]
pub struct ClausewitzSettings {
    pub key: Color,
    pub subkey: Color,
    pub op: Color,
    pub number: Color,
    pub ident: Color,
    pub string: Color,
    pub comment: Color,
    pub variable: Color,
}

impl ClausewitzSettings {
    pub fn from_palette(p: &Palette) -> Self {
        let mix_text = |col: Rgb, amt: f32| c(p.on_window.mix(col, amt));
        Self {
            key: c(p.accent),
            subkey: mix_text(p.accent, if p.light { 0.48 } else { 0.38 }),
            op: c(p.muted),
            number: c(p.warning),
            ident: c(p.success),
            string: mix_text(p.error, if p.light { 0.55 } else { 0.42 }),
            comment: c(p.outline),
            variable: c(p.warning.mix(p.accent, 0.45)),
        }
    }
}

pub struct ClausewitzHighlighter {
    settings: ClausewitzSettings,
    current_line: usize,
}

impl Highlighter for ClausewitzHighlighter {
    type Settings = ClausewitzSettings;
    type Highlight = Color;
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, Color)>;

    fn new(settings: &Self::Settings) -> Self {
        Self {
            settings: settings.clone(),
            current_line: 0,
        }
    }

    fn update(&mut self, new_settings: &Self::Settings) {
        self.settings = new_settings.clone();
    }

    fn change_line(&mut self, line: usize) {
        self.current_line = line;
    }

    fn highlight_line(&mut self, line: &str) -> Self::Iterator<'_> {
        let spans = highlight_line_spans(line, &self.settings);
        self.current_line += 1;
        spans.into_iter()
    }

    fn current_line(&self) -> usize {
        self.current_line
    }
}

pub fn format(color: &Color, _theme: &iced::Theme) -> highlighter::Format<iced::Font> {
    highlighter::Format {
        color: Some(*color),
        font: None,
    }
}

fn is_number(word: &str) -> bool {
    let s = word.strip_prefix('-').unwrap_or(word);
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.') && s.bytes().any(|b| b.is_ascii_digit())
}

fn is_op_ahead(bytes: &[u8], mut i: usize) -> bool {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= bytes.len() {
        return false;
    }
    matches!(bytes[i], b'=' | b'<' | b'>') || ((bytes[i] == b'!' || bytes[i] == b'?') && bytes.get(i + 1) == Some(&b'='))
}

fn highlight_line_spans(line: &str, s: &ClausewitzSettings) -> Vec<(Range<usize>, Color)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'#' {
            out.push((i..len, s.comment));
            break;
        }
        if b == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i += 1;
                    if i < len {
                        // Advance over the escaped UTF-8 character safely.
                        i += line[i..].chars().next().map_or(1, char::len_utf8);
                    }
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += line[i..].chars().next().map_or(1, char::len_utf8);
            }
            out.push((start..i, s.string));
            continue;
        }
        if matches!(b, b'{' | b'}' | b'=' | b'<' | b'>') {
            let start = i;
            i += 1;
            if matches!(b, b'<' | b'>' | b'=') && bytes.get(i) == Some(&b'=') {
                i += 1;
            }
            out.push((start..i, s.op));
            continue;
        }
        if matches!(b, b'!' | b'?') && bytes.get(i + 1) == Some(&b'=') {
            out.push((i..i + 2, s.op));
            i += 2;
            continue;
        }

        let start = i;
        while i < len {
            let ch = line[i..].chars().next().unwrap();
            if ch.is_whitespace() || matches!(ch, '{' | '}' | '=' | '<' | '>' | '#' | '"') {
                break;
            }
            if matches!(ch, '!' | '?') && bytes.get(i + 1) == Some(&b'=') {
                break;
            }
            i += ch.len_utf8();
        }
        let word = &line[start..i];
        let color = if word.starts_with('@') {
            s.variable
        } else if is_number(word) {
            s.number
        } else if is_op_ahead(bytes, i) {
            if start == 0 { s.key } else { s.subkey }
        } else {
            s.ident
        };
        out.push((start..i, color));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_keys_numbers_strings_comments_and_utf8() {
        let settings = ClausewitzSettings::from_palette(&Palette::default());
        let line = "\tcost = { minerals = 300 name = \"ü \\\"hi\\\"\" } # café";
        let spans = highlight_line_spans(line, &settings);

        let tokens: Vec<(&str, Color)> = spans.into_iter().map(|(r, c)| (&line[r], c)).collect();
        assert!(tokens.contains(&("cost", settings.subkey)));
        assert!(tokens.contains(&("=", settings.op)));
        assert!(tokens.contains(&("minerals", settings.subkey)));
        assert!(tokens.contains(&("300", settings.number)));
        assert!(tokens.contains(&("\"ü \\\"hi\\\"\"", settings.string)));
        assert!(tokens.contains(&("# café", settings.comment)));
    }

    #[test]
    fn highlights_top_level_key_variables_and_safe_eq() {
        let settings = ClausewitzSettings::from_palette(&Palette::default());
        let mut hl = ClausewitzHighlighter::new(&settings);
        let line0: Vec<_> = hl.highlight_line("building_lab = { owner?= @cap }").collect();
        assert_eq!(line0[0].1, settings.key);
        assert!(
            line0
                .iter()
                .any(|(r, c)| "building_lab = { owner?= @cap }"[r.clone()] == *"?=" && *c == settings.op)
        );
        assert!(
            line0
                .iter()
                .any(|(r, c)| "building_lab = { owner?= @cap }"[r.clone()] == *"@cap" && *c == settings.variable)
        );
        assert_eq!(hl.current_line(), 1);
    }
}
