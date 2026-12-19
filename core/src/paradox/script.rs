//! Parser for Paradox (Clausewitz) script: `key = value`, `key = { ... }`,
//! bare list items, quoted strings and `#` comments.
//! Span-tokenizing helpers are adapted from Codex: Stellaris
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Scalar(String),
    Block(Vec<Entry>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// `key <op> value`
    Assign { key: String, op: Op, value: Value },
    /// A bare item inside a list, e.g. `"Graphics"` in `tags = { "Graphics" }`.
    Item(Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Eq,
    Lt,
    Gt,
    Le,
    Ge,
    Ne,
    /// `?=`, the "exists and equals" operator.
    SafeEq,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Word(String),
    Quoted(String),
    Op(Op),
    Open,
    Close,
}

struct Lexer<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    line: usize,
    /// Byte offset of the next character.
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            chars: src.chars().peekable(),
            line: 1,
            pos: 0,
        }
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.chars.next()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn next_token(&mut self) -> Result<Option<(Token, usize, usize)>, ParseError> {
        loop {
            match self.chars.peek() {
                None => return Ok(None),
                Some('\n') => {
                    self.line += 1;
                    self.bump();
                }
                Some(c) if c.is_whitespace() || *c == '\u{feff}' => {
                    self.bump();
                }
                Some('#') => {
                    while let Some(&c) = self.chars.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                Some(_) => break,
            }
        }

        let line = self.line;
        let start = self.pos;
        let c = self.bump().unwrap();
        let token = match c {
            '{' => Token::Open,
            '}' => Token::Close,
            '"' => {
                let mut s = String::new();
                loop {
                    match self.bump() {
                        None => {
                            return Err(ParseError {
                                line,
                                message: "unterminated string".into(),
                            });
                        }
                        Some('"') => break,
                        Some('\\') => match self.bump() {
                            Some('"') => s.push('"'),
                            Some('\\') => s.push('\\'),
                            Some(other) => {
                                s.push('\\');
                                s.push(other);
                            }
                            None => {
                                return Err(ParseError {
                                    line,
                                    message: "unterminated string".into(),
                                });
                            }
                        },
                        Some('\n') => {
                            self.line += 1;
                            s.push('\n');
                        }
                        Some(other) => s.push(other),
                    }
                }
                Token::Quoted(s)
            }
            '=' => Token::Op(Op::Eq),
            '<' | '>' | '!' | '?' => {
                let followed_by_eq = self.chars.peek() == Some(&'=');
                if followed_by_eq {
                    self.bump();
                }
                match (c, followed_by_eq) {
                    ('<', false) => Token::Op(Op::Lt),
                    ('>', false) => Token::Op(Op::Gt),
                    ('<', true) => Token::Op(Op::Le),
                    ('>', true) => Token::Op(Op::Ge),
                    ('!', true) => Token::Op(Op::Ne),
                    ('?', true) => Token::Op(Op::SafeEq),
                    _ => {
                        return Err(ParseError {
                            line,
                            message: format!("unexpected '{c}'"),
                        });
                    }
                }
            }
            _ => {
                let mut s = String::from(c);
                while let Some(&c) = self.chars.peek() {
                    if c.is_whitespace() || matches!(c, '{' | '}' | '=' | '<' | '>' | '#' | '"') {
                        break;
                    }
                    if (c == '!' || c == '?') && self.peek_second() == Some('=') {
                        break;
                    }
                    s.push(c);
                    self.bump();
                }
                Token::Word(s)
            }
        };
        Ok(Some((token, line, start)))
    }

    fn peek_second(&self) -> Option<char> {
        let mut it = self.chars.clone();
        it.next();
        it.next()
    }
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    peeked: Option<(Token, usize, usize)>,
}

impl<'a> Parser<'a> {
    fn peek(&mut self) -> Result<Option<&(Token, usize, usize)>, ParseError> {
        if self.peeked.is_none() {
            self.peeked = self.lexer.next_token()?;
        }
        Ok(self.peeked.as_ref())
    }

    fn next(&mut self) -> Result<Option<(Token, usize, usize)>, ParseError> {
        match self.peeked.take() {
            Some(t) => Ok(Some(t)),
            None => self.lexer.next_token(),
        }
    }

    fn parse_entries(&mut self, nested: bool) -> Result<Vec<Entry>, ParseError> {
        self.parse_entries_with_spans(nested, None)
    }

    /// Parses entries, recording the byte range of each one in `spans` if
    /// given. A range covers the entry from its key through its value.
    fn parse_entries_with_spans(&mut self, nested: bool, mut spans: Option<&mut Vec<std::ops::Range<usize>>>) -> Result<Vec<Entry>, ParseError> {
        let mut entries = Vec::new();
        loop {
            let Some((token, line, start)) = self.next()? else {
                if nested {
                    return Err(ParseError {
                        line: self.lexer.line,
                        message: "missing '}'".into(),
                    });
                }
                return Ok(entries);
            };
            let first = match token {
                Token::Close if nested => return Ok(entries),
                Token::Close => {
                    return Err(ParseError {
                        line,
                        message: "unexpected '}'".into(),
                    });
                }
                Token::Op(_) => {
                    return Err(ParseError {
                        line,
                        message: "operator without a key".into(),
                    });
                }
                Token::Open => Value::Block(self.parse_entries(true)?),
                Token::Word(s) | Token::Quoted(s) => Value::Scalar(s),
            };

            if let Some((Token::Op(op), _, _)) = self.peek()? {
                let op = *op;
                self.next()?;
                let Value::Scalar(key) = first else {
                    return Err(ParseError {
                        line,
                        message: "a block cannot be used as a key".into(),
                    });
                };
                let value = self.parse_value(line)?;
                entries.push(Entry::Assign { key, op, value });
                if let Some(spans) = spans.as_deref_mut() {
                    // Nothing has been peeked past the value, so the lexer
                    // sits right after it.
                    spans.push(start..self.lexer.pos);
                }
            } else {
                entries.push(Entry::Item(first));
                if let Some(spans) = spans.as_deref_mut() {
                    // The peek above may have read past the item; its own
                    // extent is all that's needed for items.
                    spans.push(start..start);
                }
            }
        }
    }

    fn parse_value(&mut self, key_line: usize) -> Result<Value, ParseError> {
        match self.next()? {
            Some((Token::Open, _, _)) => Ok(Value::Block(self.parse_entries(true)?)),
            Some((Token::Word(s) | Token::Quoted(s), _, _)) => Ok(Value::Scalar(s)),
            Some((_, line, _)) => Err(ParseError {
                line,
                message: "expected a value".into(),
            }),
            None => Err(ParseError {
                line: key_line,
                message: "expected a value".into(),
            }),
        }
    }
}

/// Classification of a [`SpanToken`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Atom,
    Quoted,
    Op(Op),
    Open,
    Close,
}

/// A lexical token with byte offsets (`start..end`) in the source text and its
/// 1-based starting line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanToken {
    pub kind: TokenKind,
    pub value: String,
    pub start: usize,
    pub end: usize,
    pub line: usize,
}

impl Op {
    /// The operator text as written in Clausewitz script.
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Eq => "=",
            Op::Lt => "<",
            Op::Gt => ">",
            Op::Le => "<=",
            Op::Ge => ">=",
            Op::Ne => "!=",
            Op::SafeEq => "?=",
        }
    }
}

/// Tokenizes `src` into [`SpanToken`]s with exact UTF-8 byte spans while
/// skipping whitespace and `#` comments.
pub fn tokenize_spans(src: &str) -> Result<Vec<SpanToken>, ParseError> {
    let mut lexer = Lexer::new(src);
    let mut out = Vec::new();
    while let Some((token, line, start)) = lexer.next_token()? {
        let end = lexer.pos;
        let (kind, value) = match token {
            Token::Word(s) => (TokenKind::Atom, s),
            Token::Quoted(s) => (TokenKind::Quoted, s),
            Token::Op(op) => (TokenKind::Op(op), op.as_str().to_owned()),
            Token::Open => (TokenKind::Open, "{".to_owned()),
            Token::Close => (TokenKind::Close, "}".to_owned()),
        };
        out.push(SpanToken { kind, value, start, end, line });
    }
    Ok(out)
}

/// Returns the index of the `}` token matching the `{` token at `open_idx`.
pub fn find_matching_close(tokens: &[SpanToken], open_idx: usize) -> Option<usize> {
    if tokens.get(open_idx)?.kind != TokenKind::Open {
        return None;
    }
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate().skip(open_idx) {
        match tok.kind {
            TokenKind::Open => depth += 1,
            TokenKind::Close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn parse(src: &str) -> Result<Vec<Entry>, ParseError> {
    Parser {
        lexer: Lexer::new(src),
        peeked: None,
    }
    .parse_entries(false)
}

/// Like [`parse`], also returning the byte range in `src` of each top-level
/// entry, so its original text can be cut out with comments and formatting
/// intact. Items get an empty range.
pub fn parse_with_spans(src: &str) -> Result<Vec<(Entry, std::ops::Range<usize>)>, ParseError> {
    let mut spans = Vec::new();
    let entries = Parser {
        lexer: Lexer::new(src),
        peeked: None,
    }
    .parse_entries_with_spans(false, Some(&mut spans))?;
    Ok(entries.into_iter().zip(spans).collect())
}

/// A script entry with the line it starts on, for tools that report
/// positions inside blocks. `kids` is `Some` for blocks.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub key: Option<String>,
    pub value: Option<String>,
    pub line: usize,
    pub kids: Option<Vec<Node>>,
}

impl Parser<'_> {
    fn parse_nodes(&mut self, nested: bool) -> Result<Vec<Node>, ParseError> {
        let mut nodes = Vec::new();
        loop {
            let Some((token, line, _)) = self.next()? else {
                if nested {
                    return Err(ParseError {
                        line: self.lexer.line,
                        message: "missing '}'".into(),
                    });
                }
                return Ok(nodes);
            };
            let (scalar, block) = match token {
                Token::Close if nested => return Ok(nodes),
                Token::Close => {
                    return Err(ParseError {
                        line,
                        message: "unexpected '}'".into(),
                    });
                }
                Token::Op(_) => {
                    return Err(ParseError {
                        line,
                        message: "operator without a key".into(),
                    });
                }
                Token::Open => (None, Some(self.parse_nodes(true)?)),
                Token::Word(s) | Token::Quoted(s) => (Some(s), None),
            };

            if let Some((Token::Op(_), _, _)) = self.peek()? {
                self.next()?;
                let Some(key) = scalar else {
                    return Err(ParseError {
                        line,
                        message: "a block cannot be used as a key".into(),
                    });
                };
                match self.next()? {
                    Some((Token::Open, _, _)) => {
                        let kids = self.parse_nodes(true)?;
                        nodes.push(Node {
                            key: Some(key),
                            value: None,
                            line,
                            kids: Some(kids),
                        });
                    }
                    Some((Token::Word(v) | Token::Quoted(v), _, _)) => nodes.push(Node {
                        key: Some(key),
                        value: Some(v),
                        line,
                        kids: None,
                    }),
                    Some((_, l, _)) => {
                        return Err(ParseError {
                            line: l,
                            message: "expected a value".into(),
                        });
                    }
                    None => {
                        return Err(ParseError {
                            line,
                            message: "expected a value".into(),
                        });
                    }
                }
            } else {
                nodes.push(Node {
                    key: None,
                    value: scalar,
                    line,
                    kids: block,
                });
            }
        }
    }
}

/// Parses `src` into [`Node`]s. Same grammar and errors as [`parse`].
pub fn parse_lines(src: &str) -> Result<Vec<Node>, ParseError> {
    Parser {
        lexer: Lexer::new(src),
        peeked: None,
    }
    .parse_nodes(false)
}

impl Value {
    pub fn as_scalar(&self) -> Option<&str> {
        match self {
            Value::Scalar(s) => Some(s),
            Value::Block(_) => None,
        }
    }

    pub fn as_block(&self) -> Option<&[Entry]> {
        match self {
            Value::Block(b) => Some(b),
            Value::Scalar(_) => None,
        }
    }
}

/// Lookup helpers over a list of entries. Keys are matched case-insensitively,
/// as the game does.
pub trait Entries {
    fn values<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a Value> + 'a;

    fn scalar<'a>(&'a self, key: &'a str) -> Option<&'a str> {
        self.values(key).find_map(Value::as_scalar)
    }

    /// All bare scalar items of every block assigned to `key`.
    fn scalar_items(&self, key: &str) -> Vec<String> {
        self.values(key)
            .filter_map(Value::as_block)
            .flatten()
            .filter_map(|e| match e {
                Entry::Item(Value::Scalar(s)) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }
}

impl Entries for [Entry] {
    fn values<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
        self.iter().filter_map(move |e| match e {
            Entry::Assign { key: k, value, .. } if k.eq_ignore_ascii_case(key) => Some(value),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_descriptor() {
        let src = "version=\"1.0\"\ntags={\n\t\"Graphics\"\n}\nname=\"! IBS Animated Map Icons\" # trailing\nremote_file_id=\"2633444661\"";
        let entries = parse(src).unwrap();
        assert_eq!(entries.scalar("name"), Some("! IBS Animated Map Icons"));
        assert_eq!(entries.scalar("VERSION"), Some("1.0"));
        assert_eq!(entries.scalar_items("tags"), vec!["Graphics"]);
    }

    #[test]
    fn parses_operators_and_nesting() {
        let src = "trigger = { years_passed >= 10 has_flag != foo exists?=bar }\nlist = { a b { c } }";
        let entries = parse(src).unwrap();
        let trigger = entries.values("trigger").next().unwrap().as_block().unwrap();
        assert_eq!(trigger.len(), 3);
        assert!(matches!(&trigger[0], Entry::Assign { op: Op::Ge, .. }));
        assert!(matches!(&trigger[1], Entry::Assign { op: Op::Ne, .. }));
        assert!(matches!(&trigger[2], Entry::Assign { op: Op::SafeEq, key, .. } if key == "exists"));
        assert_eq!(entries.values("list").next().unwrap().as_block().unwrap().len(), 3);
    }

    #[test]
    fn records_top_level_spans() {
        let src = "# head\n@cost = 5\nbuilding_lab = {\n\tcost = @cost # ünïcode\n}\nlone\nb = \"x\"";
        let spans: Vec<&str> = parse_with_spans(src)
            .unwrap()
            .iter()
            .filter(|(_, r)| !r.is_empty())
            .map(|(_, r)| &src[r.clone()])
            .collect();
        assert_eq!(spans, ["@cost = 5", "building_lab = {\n\tcost = @cost # ünïcode\n}", "b = \"x\""]);
    }

    #[test]
    fn parse_lines_numbers_nested_keys() {
        let nodes = parse_lines("a = {\n\tb = 1\n\tc = { d = yes }\n}\n").unwrap();
        assert_eq!((nodes[0].key.as_deref(), nodes[0].line), (Some("a"), 1));
        let kids = nodes[0].kids.as_ref().unwrap();
        assert_eq!((kids[0].key.as_deref(), kids[0].line, kids[0].value.as_deref()), (Some("b"), 2, Some("1")));
        assert_eq!((kids[1].key.as_deref(), kids[1].line), (Some("c"), 3));
        let d = &kids[1].kids.as_ref().unwrap()[0];
        assert_eq!((d.key.as_deref(), d.line), (Some("d"), 3));
    }

    #[test]
    fn parse_lines_matches_parse_errors() {
        for src in ["a = {\n b = c", "a = b\n}", "= x", "a ="] {
            assert_eq!(parse_lines(src).unwrap_err(), parse(src).unwrap_err());
        }
        let items = parse_lines("tags = { \"x y\" z }").unwrap();
        let kids = items[0].kids.as_ref().unwrap();
        assert_eq!((kids[0].key.clone(), kids[0].value.as_deref()), (None, Some("x y")));
    }

    #[test]
    fn reports_unbalanced_braces() {
        assert_eq!(parse("a = {\n b = c").unwrap_err().message, "missing '}'");
        assert_eq!(parse("a = b\n}").unwrap_err().line, 2);
    }

    #[test]
    fn tokenizes_spans_with_utf8_comments_quotes_and_matching_braces() {
        let src = "# header\nkey ?= \"ü\\\"quoted\\\"\" # tail\nouter = { a >= 1 inner = { b != 2 } }\n";
        let tokens = tokenize_spans(src).unwrap();
        assert_eq!(tokens[0].kind, TokenKind::Atom);
        assert_eq!(&src[tokens[0].start..tokens[0].end], "key");
        assert_eq!(tokens[0].line, 2);
        assert_eq!(tokens[1].kind, TokenKind::Op(Op::SafeEq));
        assert_eq!(tokens[1].value, "?=");
        assert_eq!(tokens[2].kind, TokenKind::Quoted);
        assert_eq!(tokens[2].value, "ü\"quoted\"");
        assert_eq!(&src[tokens[2].start..tokens[2].end], "\"ü\\\"quoted\\\"\"");

        let outer_open = tokens.iter().position(|t| t.kind == TokenKind::Open).unwrap();
        let outer_close = find_matching_close(&tokens, outer_open).unwrap();
        assert_eq!(outer_close, tokens.len() - 1);
        assert_eq!(&src[tokens[outer_close].start..tokens[outer_close].end], "}");

        let inner_open = tokens.iter().skip(outer_open + 1).position(|t| t.kind == TokenKind::Open).unwrap() + outer_open + 1;
        let inner_close = find_matching_close(&tokens, inner_open).unwrap();
        assert!(inner_close < outer_close);
        assert_eq!(find_matching_close(&tokens, 0), None);
        assert_eq!(find_matching_close(&tokens[..tokens.len() - 1], outer_open), None);
    }
}
