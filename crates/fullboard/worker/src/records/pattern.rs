//! A small regular-expression matcher for `Query.regex` filters.
//!
//! D1 runs SQLite without extensions and does not allow registering a scalar
//! function, so `column REGEXP ?` — what the reference SQL adapters compile —
//! cannot run inside D1. The record read path evaluates `regex` filters in the
//! Worker instead: the query compiles a coarse SQL prefilter from the pattern's
//! mandatory literal prefix and [`Pattern`] runs over the candidate rows, as
//! [`crate::catalog_page`] documents.
//!
//! The dialect is the subset of POSIX extended regular expressions the
//! reference adapters accept (PostgreSQL `~` / MySQL `REGEXP`) that clients
//! use in practice:
//!
//! * literals, `.`, `^`, `$`, `\b` word boundaries;
//! * `*`, `+`, `?`, `{m}`, `{m,}`, `{m,n}` (at most 1000 repetitions);
//! * `[...]` classes with ranges, negation and `\d \D \w \W \s \S` members;
//! * `(...)` and `(?:...)` groups, and `|` alternation;
//! * a leading `(?i)` for ASCII case-insensitive matching, which PostgreSQL
//!   spells the same way.
//!
//! Backreferences, look-around, named groups, Unicode property classes and
//! POSIX character classes (`[[:alpha:]]`) are rejected at compile time, so a
//! pattern the matcher cannot decide answers `400 general_query_invalid`
//! instead of silently matching a subset. A match is bounded by
//! [`BUDGET`] steps; a pathological pattern that exhausts it does not match,
//! and the read never runs longer than a normal page scan.

/// Backtracking steps one [`Pattern::is_match`] call may take. A page of
/// 5000 candidate rows therefore stays under a second of Worker CPU for
/// ordinary patterns.
const BUDGET: u32 = 20_000;

/// The longest pattern the compiler accepts. The reference passes any
/// pattern to the database; this bound keeps a single request's compile and
/// match work predictable.
pub(crate) const MAX_PATTERN: usize = 1024;

#[derive(Clone)]
pub(crate) struct Pattern {
    alternatives: Vec<Vec<Piece>>,
    case_insensitive: bool,
}

#[derive(Clone)]
struct Piece {
    atom: Atom,
    min: usize,
    max: Option<usize>,
}

#[derive(Clone)]
enum Atom {
    Literal(char),
    Any,
    Class(Class),
    Start,
    End,
    WordBoundary,
    Group(Vec<Vec<Piece>>),
}

#[derive(Clone)]
struct Class {
    negated: bool,
    items: Vec<ClassItem>,
}

#[derive(Clone)]
enum ClassItem {
    Char(char),
    Range(char, char),
}

impl Pattern {
    pub(crate) fn compile(pattern: &str) -> Result<Self, ()> {
        if pattern.is_empty() || pattern.chars().count() > MAX_PATTERN {
            return Err(());
        }
        let mut chars = pattern.chars().collect::<Vec<_>>();
        let mut case_insensitive = false;
        // PostgreSQL accepts an embedded option group at the start of an ARE.
        if chars.starts_with(&['(', '?', 'i', ')']) {
            case_insensitive = true;
            chars.drain(..4);
        }
        let mut parser = Parser { chars, at: 0 };
        let alternatives = parser.expression()?;
        if parser.at != parser.chars.len() {
            return Err(());
        }
        Ok(Self { alternatives, case_insensitive })
    }

    /// Whether the pattern matches anywhere in `subject`, as PostgreSQL's `~`.
    pub(crate) fn is_match(&self, subject: &str) -> bool {
        let text = subject.chars().collect::<Vec<_>>();
        let mut budget = BUDGET;
        for start in 0..=text.len() {
            if !self.expression_ends(&self.alternatives, &text, start, &mut budget).is_empty() {
                return true;
            }
            if budget == 0 {
                break;
            }
        }
        false
    }

    fn expression_ends(
        &self,
        expression: &[Vec<Piece>],
        text: &[char],
        position: usize,
        budget: &mut u32,
    ) -> Vec<usize> {
        let mut ends = Vec::new();
        for sequence in expression {
            ends.extend(self.sequence_ends(sequence, text, position, budget));
        }
        normalize(ends)
    }

    fn sequence_ends(&self, sequence: &[Piece], text: &[char], position: usize, budget: &mut u32) -> Vec<usize> {
        let mut positions = vec![position];
        for piece in sequence {
            let mut next = Vec::new();
            for position in positions {
                next.extend(self.piece_ends(piece, text, position, budget));
                if *budget == 0 {
                    break;
                }
            }
            if next.is_empty() {
                return Vec::new();
            }
            positions = normalize(next);
        }
        positions
    }

    fn piece_ends(&self, piece: &Piece, text: &[char], start: usize, budget: &mut u32) -> Vec<usize> {
        let mut ends = Vec::new();
        let mut frontier = vec![start];
        let mut count = 0usize;
        loop {
            if count >= piece.min {
                ends.extend(frontier.iter().copied());
            }
            if piece.max.is_some_and(|max| count >= max) {
                break;
            }
            let mut next = Vec::new();
            for position in &frontier {
                if *budget == 0 {
                    break;
                }
                for end in self.atom_ends(&piece.atom, text, *position, budget) {
                    if end != *position || count + 1 <= piece.min {
                        next.push(end);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = normalize(next);
            count += 1;
            if count > text.len() + 1 {
                break;
            }
        }
        normalize(ends)
    }

    fn atom_ends(&self, atom: &Atom, text: &[char], position: usize, budget: &mut u32) -> Vec<usize> {
        if *budget == 0 {
            return Vec::new();
        }
        *budget -= 1;
        match atom {
            Atom::Literal(expected) => {
                if text.get(position).is_some_and(|actual| self.equal(*actual, *expected)) {
                    vec![position + 1]
                } else {
                    Vec::new()
                }
            }
            Atom::Any => {
                if position < text.len() {
                    vec![position + 1]
                } else {
                    Vec::new()
                }
            }
            Atom::Class(class) => {
                if text.get(position).is_some_and(|actual| class.matches(*actual, self.case_insensitive)) {
                    vec![position + 1]
                } else {
                    Vec::new()
                }
            }
            Atom::Start => {
                if position == 0 {
                    vec![position]
                } else {
                    Vec::new()
                }
            }
            Atom::End => {
                if position == text.len() {
                    vec![position]
                } else {
                    Vec::new()
                }
            }
            Atom::WordBoundary => {
                let before = position
                    .checked_sub(1)
                    .and_then(|index| text.get(index))
                    .is_some_and(|value| value.is_alphanumeric() || *value == '_');
                let after = text.get(position).is_some_and(|value| value.is_alphanumeric() || *value == '_');
                if before != after { vec![position] } else { Vec::new() }
            }
            Atom::Group(expression) => self.expression_ends(expression, text, position, budget),
        }
    }

    fn equal(&self, actual: char, expected: char) -> bool {
        if self.case_insensitive { actual.eq_ignore_ascii_case(&expected) } else { actual == expected }
    }
}

impl Class {
    fn matches(&self, value: char, case_insensitive: bool) -> bool {
        let value = if case_insensitive { value.to_ascii_lowercase() } else { value };
        let found = self.items.iter().any(|item| match item {
            ClassItem::Char(expected) => {
                if case_insensitive {
                    value == expected.to_ascii_lowercase()
                } else {
                    value == *expected
                }
            }
            ClassItem::Range(start, end) => {
                let (start, end) = if case_insensitive {
                    (start.to_ascii_lowercase(), end.to_ascii_lowercase())
                } else {
                    (*start, *end)
                };
                start <= value && value <= end
            }
        });
        found != self.negated
    }
}

fn normalize(mut values: Vec<usize>) -> Vec<usize> {
    values.sort_unstable();
    values.dedup();
    values
}

struct Parser {
    chars: Vec<char>,
    at: usize,
}

impl Parser {
    fn expression(&mut self) -> Result<Vec<Vec<Piece>>, ()> {
        let mut alternatives = vec![self.sequence()?];
        while self.peek() == Some('|') {
            self.at += 1;
            alternatives.push(self.sequence()?);
        }
        Ok(alternatives)
    }

    fn sequence(&mut self) -> Result<Vec<Piece>, ()> {
        let mut sequence = Vec::new();
        while let Some(character) = self.peek() {
            if character == '|' || character == ')' {
                break;
            }
            sequence.push(self.piece()?);
        }
        Ok(sequence)
    }

    fn piece(&mut self) -> Result<Piece, ()> {
        let atom = self.atom()?;
        let (min, max) = match self.peek() {
            Some('*') => {
                self.at += 1;
                (0, None)
            }
            Some('+') => {
                self.at += 1;
                (1, None)
            }
            Some('?') => {
                self.at += 1;
                (0, Some(1))
            }
            Some('{') => match self.braces() {
                Some(repetition) => repetition,
                // A `{` that does not start a valid repetition is a literal, as in PCRE.
                None => return Ok(Piece { atom, min: 1, max: Some(1) }),
            },
            _ => (1, Some(1)),
        };
        if max.is_some_and(|max| max > 1000) {
            return Err(());
        }
        Ok(Piece { atom, min, max })
    }

    fn braces(&mut self) -> Option<(usize, Option<usize>)> {
        let saved = self.at;
        self.at += 1;
        let min = self.number()?;
        let max = match self.peek() {
            Some('}') => {
                self.at += 1;
                Some(min)
            }
            Some(',') => {
                self.at += 1;
                if self.peek() == Some('}') {
                    self.at += 1;
                    None
                } else {
                    let max = self.number()?;
                    if self.peek() != Some('}') {
                        return self.rewind(saved);
                    }
                    self.at += 1;
                    Some(max)
                }
            }
            _ => return self.rewind(saved),
        };
        if max.is_some_and(|max| max < min) {
            return self.rewind(saved);
        }
        Some((min, max))
    }

    fn rewind(&mut self, saved: usize) -> Option<(usize, Option<usize>)> {
        self.at = saved;
        None
    }

    fn number(&mut self) -> Option<usize> {
        let start = self.at;
        while self.peek().is_some_and(|character| character.is_ascii_digit()) {
            self.at += 1;
        }
        if start == self.at {
            return None;
        }
        self.chars[start..self.at].iter().collect::<String>().parse().ok()
    }

    fn atom(&mut self) -> Result<Atom, ()> {
        let character = self.peek().ok_or(())?;
        match character {
            '(' => {
                self.at += 1;
                if self.peek() == Some('?') {
                    self.at += 1;
                    if self.peek() != Some(':') {
                        return Err(());
                    }
                    self.at += 1;
                }
                let expression = self.expression()?;
                if self.peek() != Some(')') {
                    return Err(());
                }
                self.at += 1;
                Ok(Atom::Group(expression))
            }
            '[' => self.class(),
            '.' => {
                self.at += 1;
                Ok(Atom::Any)
            }
            '^' => {
                self.at += 1;
                Ok(Atom::Start)
            }
            '$' => {
                self.at += 1;
                Ok(Atom::End)
            }
            '\\' => {
                self.at += 1;
                self.escape(false)
            }
            '*' | '+' | '?' => Err(()),
            character => {
                self.at += 1;
                Ok(Atom::Literal(character))
            }
        }
    }

    fn class(&mut self) -> Result<Atom, ()> {
        self.at += 1;
        let negated = if self.peek() == Some('^') {
            self.at += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let character = self.peek().ok_or(())?;
            // POSIX character classes (`[[:alpha:]]`) and collating symbols
            // (`[[.a.]]`, `[[=a=]]`) are not part of the supported dialect.
            if character == '[' && matches!(self.chars.get(self.at + 1), Some(':') | Some('.') | Some('=')) {
                return Err(());
            }
            if character == ']' && !first {
                self.at += 1;
                break;
            }
            first = false;
            if character == '\\' {
                self.at += 1;
                match self.escape(true)? {
                    Atom::Literal(value) => items.push(ClassItem::Char(value)),
                    Atom::Class(class) => items.extend(class.items),
                    _ => return Err(()),
                }
                continue;
            }
            self.at += 1;
            if self.peek() == Some('-') && self.chars.get(self.at + 1).is_some_and(|next| *next != ']') {
                self.at += 1;
                let end = match self.peek().ok_or(())? {
                    '\\' => {
                        self.at += 1;
                        match self.escape(true)? {
                            Atom::Literal(value) => value,
                            _ => return Err(()),
                        }
                    }
                    value => {
                        self.at += 1;
                        value
                    }
                };
                items.push(ClassItem::Range(character, end));
            } else {
                items.push(ClassItem::Char(character));
            }
        }
        Ok(Atom::Class(Class { negated, items }))
    }

    fn escape(&mut self, in_class: bool) -> Result<Atom, ()> {
        let character = self.peek().ok_or(())?;
        self.at += 1;
        let class = |items: &[(char, char)]| {
            Atom::Class(Class {
                negated: false,
                items: items.iter().map(|(start, end)| ClassItem::Range(*start, *end)).collect(),
            })
        };
        Ok(match character {
            'd' => class(&[('0', '9')]),
            'D' => Atom::Class(Class { negated: true, items: vec![ClassItem::Range('0', '9')] }),
            'w' => class(&[('0', '9'), ('A', 'Z'), ('a', 'z'), ('_', '_')]),
            'W' => Atom::Class(Class {
                negated: true,
                items: vec![
                    ClassItem::Range('0', '9'),
                    ClassItem::Range('A', 'Z'),
                    ClassItem::Range('a', 'z'),
                    ClassItem::Char('_'),
                ],
            }),
            's' => class(&[(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r'), ('\x0b', '\x0c')]),
            'S' => Atom::Class(Class {
                negated: true,
                items: vec![
                    ClassItem::Char(' '),
                    ClassItem::Char('\t'),
                    ClassItem::Char('\n'),
                    ClassItem::Char('\r'),
                    ClassItem::Range('\x0b', '\x0c'),
                ],
            }),
            'b' if !in_class => Atom::WordBoundary,
            'n' => Atom::Literal('\n'),
            'r' => Atom::Literal('\r'),
            't' => Atom::Literal('\t'),
            'f' => Atom::Literal('\x0c'),
            'v' => Atom::Literal('\x0b'),
            'x' => {
                let mut value = 0u32;
                for _ in 0..2 {
                    let digit = self.peek().and_then(|digit| digit.to_digit(16)).ok_or(())?;
                    value = value * 16 + digit;
                    self.at += 1;
                }
                Atom::Literal(char::from_u32(value).ok_or(())?)
            }
            character if character.is_ascii_digit() => return Err(()),
            character if character.is_ascii_alphabetic() => return Err(()),
            character => Atom::Literal(character),
        })
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }
}

/// The literal every match of `pattern` starts with, if one can be read
/// without evaluating the pattern: `(anchored, literal)`.
///
/// A leading `^` means the literal is a prefix of the subject; otherwise it
/// is the start of the matched substring, so it still occurs somewhere in the
/// subject. The caller uses this only as a coarse SQL prefilter; the pattern
/// itself decides the row.
pub(crate) fn literal_run(pattern: &str) -> Option<(bool, String)> {
    if pattern.contains("(?") {
        return None;
    }
    let mut chars = pattern.chars().peekable();
    let anchored = chars.peek() == Some(&'^');
    if anchored {
        chars.next();
    }
    let mut literal = String::new();
    while let Some(character) = chars.next() {
        match character {
            '.' | '*' | '+' | '?' | '[' | ']' | '(' | ')' | '{' | '}' | '|' | '^' | '$' => break,
            '\\' => match chars.next() {
                Some(
                    escaped @ ('.' | '*' | '+' | '?' | '[' | ']' | '(' | ')' | '{' | '}' | '|' | '^' | '$' | '\\'),
                ) => {
                    literal.push(escaped);
                }
                _ => break,
            },
            character => literal.push(character),
        }
        if literal.len() >= 64 {
            break;
        }
    }
    (!literal.is_empty()).then_some((anchored, literal))
}

#[cfg(test)]
mod tests {
    use super::Pattern;

    fn matches(pattern: &str, subject: &str) -> bool {
        Pattern::compile(pattern).expect("pattern compiles").is_match(subject)
    }

    #[test]
    fn literals_and_anchors() {
        assert!(matches("^abc$", "abc"));
        assert!(!matches("^abc$", "abcd"));
        assert!(!matches("^abc$", "xabc"));
        assert!(matches("bc", "abcd"));
        assert!(matches("^$", ""));
        assert!(!matches("^$", "x"));
    }

    #[test]
    fn repeats_and_alternation() {
        assert!(matches("^ab*c$", "ac"));
        assert!(matches("^ab*c$", "abbbbc"));
        assert!(!matches("^ab+c$", "ac"));
        assert!(matches("^a{2,3}$", "aa"));
        assert!(matches("^a{2,3}$", "aaa"));
        assert!(!matches("^a{2,3}$", "a"));
        assert!(matches("^(cat|dog)s?$", "cats"));
        assert!(matches("^(cat|dog)s?$", "dog"));
    }

    #[test]
    fn classes_and_escapes() {
        assert!(matches("^[a-c]+$", "abccba"));
        assert!(!matches("^[^a-c]+$", "abc"));
        assert!(matches(r"^\d{3}-\d{2}$", "123-45"));
        assert!(matches(r"^\w+@\w+\.\w+$", "user@example.test"));
        assert!(matches("(?i)^HELLO$", "hello"));
        // PostgreSQL (the reference default `_APP_DB_ADAPTER`) only accepts
        // embedded options at the start of an ARE.
        assert!(Pattern::compile("^(?i)HELLO$").is_err());
        assert!(matches(r"^\bcat\b$", "cat"));
        assert!(!matches(r"^\bcat\b$", "scatter"));
    }

    #[test]
    fn rejects_unsupported_syntax() {
        assert!(Pattern::compile("(?=abc)").is_err());
        assert!(Pattern::compile(r"(a)\1").is_err());
        assert!(Pattern::compile("[[:alpha:]]").is_err());
    }
}
