//! Lexical shell scan: splits a command line into logical words and shell
//! operators, and produces the masked text the AST parser consumes.
//!
//! The scan is quote-aware and performs no expansion. Every byte is classified
//! as one of:
//!
//! - a word byte: it belongs to logical word `owner` after quote removal and
//!   unescaping, with the unquoted `spelling` to emit;
//! - an operator byte: shell punctuation such as `&&`, `|`, `>`;
//! - text: emitted verbatim but owned by no word (comments, here-document
//!   bodies, whitespace).
//!
//! `tree-sitter-bash` only recognises an operator delimited by whitespace, so
//! `a&&b` would parse as one word. The masked text therefore separates every
//! operator with spaces and collapses whitespace to one space, so the parser
//! sees `a && b`. Word bytes are emitted in their unquoted spelling, keeping a
//! word whole even with a quote inside it (`a"b"c`). `owner` maps every masked
//! byte to its word id (`0` for spacing and operators).

/// Longest spellings first, so `&&` is tested before `&`.
const OPERATORS: &[&str] = &[
    "&&", "||", ";;", ";;&", "|&", "&>>", ">>", ">&", "<<<", "<<-", "<<", "<&", "<>", ">|", ";",
    "&", "|", "<", ">", "(", ")",
];

/// Sentinel owner for bytes that belong to no word.
const NO_WORD: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Word,
    Operator,
    Text,
}

#[derive(Clone, Copy)]
struct ByteFact {
    role: Role,
    owner: u32,
    spelling: char,
    /// Offset (in bytes) from this byte to the first byte of its operator
    /// token, when the byte belongs to an operator inside a multi-byte token.
    token: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    None,
    Single,
    Double,
    AnsiC,
}

/// The result of scanning one command line.
pub(crate) struct Scan {
    /// Masked source for the parser.
    pub text: String,
    /// Logical value of each word, indexed by word id.
    pub words: Vec<String>,
    /// Word id of each masked byte; `0` marks spacing and operators.
    pub owner: Vec<u32>,
}

pub(crate) struct Scanner<'a> {
    source: &'a str,
}

/// `2>&1`-style descriptor redirections: the digit is part of the spelling.
const DESCRIPTOR_HEADS: &[&str] = &["0<&", "1>&", "2>&", "3>&", "0>>", "1>>", "2>>"];

impl<'a> Scanner<'a> {
    pub(crate) fn new(source: &'a str) -> Self {
        Self { source }
    }

    pub(crate) fn run(self) -> Scan {
        let chars: Vec<(usize, char)> = self.source.char_indices().collect();
        let mut lexer = Lexer::new(self.source, &chars);
        lexer.run();
        render(&chars, &lexer.facts, lexer.words)
    }
}

struct Lexer<'a> {
    source: &'a str,
    chars: &'a [(usize, char)],
    facts: Vec<ByteFact>,
    words: Vec<String>,
    value: String,
    current: u32,
    open: bool,
}

impl<'a> Lexer<'a> {
    fn new(source: &'a str, chars: &'a [(usize, char)]) -> Self {
        Self {
            source,
            chars,
            facts: vec![
                ByteFact {
                    role: Role::Text,
                    owner: NO_WORD,
                    spelling: ' ',
                    token: 0,
                };
                source.len()
            ],
            words: Vec::new(),
            value: String::new(),
            current: 0,
            open: false,
        }
    }

    fn run(&mut self) {
        let mut i = 0;
        let mut state = State::None;
        let mut comment = false;
        let mut heredoc: Option<String> = None;
        let mut line_start = true;

        while i < self.chars.len() {
            let (offset, ch) = self.chars[i];

            if heredoc.is_some() && line_start {
                let end = next_line(self.chars, i);
                let line: String = self.chars[i..end].iter().map(|(_, c)| *c).collect();
                let candidate = line.trim_end_matches(['\r', '\n']);
                if candidate.trim_start_matches('\t') == heredoc.clone().unwrap_or_default() {
                    heredoc = None;
                }
                i = if end < self.chars.len() { end + 1 } else { end };
                line_start = true;
                continue;
            }

            if comment {
                if ch == '\n' {
                    comment = false;
                    line_start = true;
                }
                i += 1;
                continue;
            }

            match state {
                State::Single => {
                    if ch == '\'' {
                        self.take_owned(offset, ch);
                        state = State::None;
                    } else {
                        self.take(offset, ch, ch);
                    }
                }
                State::Double => match ch {
                    '\\' if matches!(self.peek(i), Some('$' | '`' | '"' | '\\')) => {
                        let next = self.peek(i).unwrap_or_default();
                        self.take(offset, ch, next);
                        self.take(self.chars[i + 1].0, next, next);
                        i += 1;
                    }
                    '\\' if self.peek(i) == Some('\n') => i += 1,
                    '\\' => self.take(offset, ch, ch),
                    '"' => {
                        self.take_owned(offset, ch);
                        state = State::None;
                    }
                    _ => self.take(offset, ch, ch),
                },
                State::AnsiC => match ch {
                    '\\' if i + 1 < self.chars.len() => {
                        let (next_offset, next) = self.chars[i + 1];
                        self.take(offset, ch, next);
                        self.take(next_offset, next, next);
                        i += 1;
                    }
                    '\'' => {
                        self.take(offset, ch, ch);
                        state = State::None;
                        self.close();
                    }
                    _ => self.take(offset, ch, ch),
                },
                State::None => match ch {
                    '\'' => {
                        self.open();
                        self.take_owned(offset, ch);
                        state = State::Single;
                    }
                    '"' => {
                        self.open();
                        self.take_owned(offset, ch);
                        state = State::Double;
                    }
                    '$' if self.peek(i) == Some('\'') => {
                        self.open();
                        self.take(offset, ch, ch);
                        let (next_offset, next) = self.chars[i + 1];
                        self.take(next_offset, next, next);
                        state = State::AnsiC;
                        i += 1;
                    }
                    '\\' if i + 1 < self.chars.len() => {
                        let (next_offset, next) = self.chars[i + 1];
                        if next == '\n' {
                            i += 1;
                        } else {
                            self.open();
                            self.take(offset, ch, next);
                            self.take(next_offset, next, next);
                            i += 1;
                        }
                    }
                    ' ' | '\t' => self.close(),
                    '\n' => {
                        self.close();
                        line_start = true;
                    }
                    '#' if !self.open => comment = true,
                    _ => match punctuation_at(self.source, offset) {
                        Some(operator @ ("<<" | "<<-")) => {
                            self.close();
                            let end = skip_word(self.source, offset + operator.len());
                            let mut delimiter = String::new();
                            for (delimiter_offset, delimiter_ch) in
                                &self.chars[offset + operator.len()..end]
                            {
                                self.facts[*delimiter_offset] = ByteFact {
                                    role: Role::Word,
                                    owner: NO_WORD,
                                    spelling: *delimiter_ch,
                                    token: 0,
                                };
                                if !matches!(delimiter_ch, '"' | '\'' | '\\') {
                                    delimiter.push(*delimiter_ch);
                                }
                            }
                            if !delimiter.is_empty() {
                                heredoc = Some(delimiter);
                            }
                            self.mark_operator(offset, operator);
                            i = end;
                            if self.chars.get(i).is_some_and(|(_, ch)| *ch == '\n') {
                                i += 1;
                                line_start = true;
                            } else {
                                line_start = false;
                            }
                            continue;
                        }
                        Some(operator) => {
                            self.close();
                            self.mark_operator(offset, operator);
                            i += operator.chars().count() - 1;
                        }
                        None => self.take(offset, ch, ch),
                    },
                },
            }
            line_start = line_start && ch == '\n';
            i += 1;
        }
        self.close();
    }

    fn peek(&self, i: usize) -> Option<char> {
        self.chars.get(i + 1).map(|(_, ch)| *ch)
    }

    fn open(&mut self) {
        if !self.open {
            self.open = true;
            self.value.clear();
            self.current = self.words.len() as u32;
        }
    }

    fn take(&mut self, offset: usize, ch: char, spelling: char) {
        self.open();
        let owner = self.current;
        let fact = ByteFact {
            role: Role::Word,
            owner,
            spelling,
            token: 0,
        };
        self.facts[offset..offset + ch.len_utf8()].fill(fact);
        self.value.push(spelling);
    }

    /// Marks `ch` as part of the current word without adding it to the value
    /// (for quote delimiters).
    fn take_owned(&mut self, offset: usize, ch: char) {
        self.open();
        let fact = ByteFact {
            role: Role::Word,
            owner: self.current,
            spelling: ch,
            token: 0,
        };
        self.facts[offset..offset + ch.len_utf8()].fill(fact);
    }

    fn close(&mut self) {
        if self.open {
            self.words.push(std::mem::take(&mut self.value));
        }
        self.open = false;
    }

    fn mark_operator(&mut self, offset: usize, operator: &str) {
        let mut index = offset;
        for op_ch in operator.chars() {
            let end = index + op_ch.len_utf8();
            self.facts[index..end].fill(ByteFact {
                role: Role::Operator,
                owner: NO_WORD,
                spelling: op_ch,
                token: u16::try_from(index - offset).unwrap_or(0),
            });
            index = end;
        }
    }
}

fn render(chars: &[(usize, char)], facts: &[ByteFact], words: Vec<String>) -> Scan {
    let mut text = String::new();
    let mut owner: Vec<u32> = Vec::new();
    let mut leading_space = false;
    let mut index = 0;
    while index < chars.len() {
        let (offset, ch) = chars[index];
        let fact = facts[offset];
        match fact.role {
            Role::Operator => {
                // Emit the whole token atomically so `&&` is not split into
                // two `&`.
                let token_start = offset - usize::from(fact.token);
                let mut token_end = offset + ch.len_utf8();
                let mut next = index + 1;
                while let Some(&(next_offset, next_ch)) = chars.get(next) {
                    let next_fact = facts[next_offset];
                    let belongs = next_fact.role == Role::Operator
                        && usize::from(next_fact.token) == next_offset - token_start;
                    if !belongs {
                        break;
                    }
                    token_end = next_offset + next_ch.len_utf8();
                    next += 1;
                }
                with_space(&mut text, &mut owner, true);
                text.push_str(&chars_to_string(&chars[index..next]));
                let len = token_end - token_start;
                owner.extend(std::iter::repeat_n(0, len));
                text.push(' ');
                owner.push(0);
                leading_space = true;
                index = next;
                continue;
            }
            Role::Text => {
                if ch == '\n' {
                    text.push('\n');
                    owner.push(0);
                } else if ch.is_whitespace() {
                    // Dropped: the next word is separated by `with_space`.
                }
                leading_space = true;
            }
            Role::Word if fact.spelling.is_whitespace() => {
                // A literal space inside a word (from `a\ b` or a quote)
                // must not split it for the parser.
                text.push('\\');
                owner.push(fact.owner);
                text.push(' ');
                owner.push(fact.owner);
                leading_space = false;
            }
            Role::Word => {
                with_space(&mut text, &mut owner, leading_space);
                leading_space = false;
                text.push(fact.spelling);
                owner.extend(std::iter::repeat_n(fact.owner, fact.spelling.len_utf8()));
            }
        }
        index += 1;
    }
    debug_assert_eq!(text.len(), owner.len());
    Scan { text, words, owner }
}

fn chars_to_string(chars: &[(usize, char)]) -> String {
    chars.iter().map(|(_, ch)| *ch).collect()
}

fn with_space(text: &mut String, owner: &mut Vec<u32>, needed: bool) {
    if needed && !text.is_empty() && !text.ends_with(' ') {
        text.push(' ');
        owner.push(0);
    }
}

fn punctuation_at(source: &str, index: usize) -> Option<&'static str> {
    let rest = source.get(index..)?;
    if let Some(head) = DESCRIPTOR_HEADS.iter().find(|op| rest.starts_with(**op)) {
        return Some(head);
    }
    let op = OPERATORS.iter().find(|op| rest.starts_with(**op))?;
    // A multi-character operator must not be split across a later whitespace
    // rewrite; only the spelling matters.
    Some(op)
}

fn skip_word(source: &str, from: usize) -> usize {
    let bytes = source.as_bytes();
    let mut index = from;
    while let Some(&byte) = bytes.get(index) {
        if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            break;
        }
        index += 1;
    }
    index
}

fn next_line(chars: &[(usize, char)], start: usize) -> usize {
    chars[start..]
        .iter()
        .position(|(_, ch)| *ch == '\n')
        .map_or(chars.len(), |offset| start + offset)
}
