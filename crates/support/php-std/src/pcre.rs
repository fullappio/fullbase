//! PHP's PCRE functions: `preg_match`, `preg_match_all`, `preg_replace`,
//! `preg_split` and `preg_quote`.
//!
//! | PHP | Rust |
//! |---|---|
//! | `preg_match($p, $s, $m, $flags, $offset)` | [`preg_match`] |
//! | `preg_match($p, $s)` | [`preg_match_bare`] |
//! | `preg_match_all($p, $s, $m, $flags, $offset)` | [`preg_match_all`] |
//! | `preg_replace($p, $r, $s, $limit, $count)` | [`preg_replace`] |
//! | `preg_split($p, $s, $limit, $flags)` | [`preg_split`] |
//! | `preg_quote($s, $delimiter)` | [`preg_quote`] |
//! | `preg_match($p, $s, $m) === 1` on a pattern compiled once | [`Regex::compiled`], [`Regex::captures`], [`Regex::is_match`] |
//! | `preg_last_error()` / `preg_last_error_msg()` | [`PregError`] in every result |
//!
//! Two backends implement the same API:
//!
//! * The default one is PCRE2 10.44 with its JIT, the library and version PHP
//!   8.5 bundles. User patterns must behave exactly as in PHP, down to where
//!   `pcre.backtrack_limit` and the JIT stack run out, and only PCRE2 itself
//!   does that: `build.rs` compiles the sources PHP 8.5 bundles
//!   (`ext/pcre/pcre2lib`), and the backend calls them as
//!   `ext/pcre/php_pcre.c` does. Patterns are delimited and take modifiers
//!   exactly as `pcre_get_compiled_regex_cache()` parses them, then go
//!   through PHP's per-process cache of compiled patterns.
//! * The `wasm` feature selects a pure-Rust backend on the `regex` crate
//!   instead, because PCRE2's C sources cannot be built for
//!   `wasm32-unknown-unknown`. It covers the subset the Utopia crates use
//!   (alternation, classes, groups, lazy quantifiers, Unicode properties,
//!   `\b`, the `i m s x A u` modifiers) and returns a [`CompileFailure`] for
//!   patterns it cannot honour; it does not reproduce PCRE2's backtracking
//!   limits, JIT stack or cache.

use std::fmt;
use std::sync::atomic::{AtomicU8, Ordering};

#[cfg(not(feature = "wasm"))]
mod native;
#[cfg(feature = "wasm")]
mod wasm;

#[cfg(not(feature = "wasm"))]
pub use native::*;
#[cfg(feature = "wasm")]
pub use wasm::*;

#[cfg(not(feature = "wasm"))]
pub(crate) use native::{engine_match, is_letter_or_number};
#[cfg(feature = "wasm")]
pub(crate) use wasm::{engine_match, is_letter_or_number};

/// The Unicode version of PCRE2's tables (PHP's "PCRE Unicode Version").
pub const UNICODE_VERSION: &str = "15.0.0";

/// Orders `preg_match_all()` results by group, as PHP's `PREG_PATTERN_ORDER`.
pub const PREG_PATTERN_ORDER: i64 = 1;
/// Orders `preg_match_all()` results by match, as PHP's `PREG_SET_ORDER`.
pub const PREG_SET_ORDER: i64 = 2;
/// Returns each match with its byte offset, as PHP's `PREG_OFFSET_CAPTURE`.
pub const PREG_OFFSET_CAPTURE: i64 = 1 << 8;
/// Reports unmatched groups as `null`, as PHP's `PREG_UNMATCHED_AS_NULL`.
pub const PREG_UNMATCHED_AS_NULL: i64 = 1 << 9;
/// Leaves empty pieces out of `preg_split()`, as PHP's `PREG_SPLIT_NO_EMPTY`.
pub const PREG_SPLIT_NO_EMPTY: i64 = 1;
/// Returns the delimiter's captured groups from `preg_split()` too, as PHP's `PREG_SPLIT_DELIM_CAPTURE`.
pub const PREG_SPLIT_DELIM_CAPTURE: i64 = 2;
/// Returns each `preg_split()` piece with its byte offset, as PHP's `PREG_SPLIT_OFFSET_CAPTURE`.
pub const PREG_SPLIT_OFFSET_CAPTURE: i64 = 4;

/// A PHP array key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    /// An integer key.
    Int(i64),
    /// A string key, as bytes.
    Str(Vec<u8>),
}

/// The PHP values the `preg_*` functions build.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// PHP `null`.
    Null,
    /// A PHP `bool`.
    Bool(bool),
    /// A PHP `int`.
    Int(i64),
    /// A PHP `string`, as bytes.
    Str(Vec<u8>),
    /// A PHP array.
    Array(Array),
}

/// An ordered PHP array.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Array {
    entries: Vec<(Key, Value)>,
    next: i64,
}

impl Array {
    /// An empty array.
    pub fn new() -> Self {
        Self::default()
    }

    /// The key-value pairs, in order.
    pub fn entries(&self) -> &[(Key, Value)] {
        &self.entries
    }

    /// The number of elements.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the array has no elements.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the keys are `0, 1, 2...` in order (`array_is_list`).
    pub fn is_list(&self) -> bool {
        self.entries.iter().enumerate().all(|(i, (k, _))| *k == Key::Int(i as i64))
    }

    /// The value at `key`, if any.
    pub fn get(&self, key: &Key) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// `$array[] = $value`.
    pub fn push(&mut self, value: Value) {
        let k = self.next;
        self.entries.push((Key::Int(k), value));
        self.next = k + 1;
    }

    /// `$array[$key] = $value` (`zend_hash_update`): an existing key keeps
    /// its position.
    pub fn update(&mut self, key: Key, value: Value) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value;
            return;
        }
        self.insert_new(key, value);
    }

    /// `zend_hash_add`: only when the key is absent.
    pub fn add(&mut self, key: Key, value: Value) -> bool {
        if self.entries.iter().any(|(k, _)| *k == key) {
            return false;
        }
        self.insert_new(key, value);
        true
    }

    fn insert_new(&mut self, key: Key, value: Value) {
        if let Key::Int(i) = key
            && i >= self.next
        {
            self.next = i.saturating_add(1);
        }
        self.entries.push((key, value));
    }
}

/// `preg_last_error()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PregError {
    /// `PREG_NO_ERROR`.
    None,
    /// `PREG_INTERNAL_ERROR`.
    Internal,
    /// `PREG_BACKTRACK_LIMIT_ERROR`: `pcre.backtrack_limit` was reached.
    BacktrackLimit,
    /// `PREG_RECURSION_LIMIT_ERROR`: `pcre.recursion_limit` was reached.
    RecursionLimit,
    /// `PREG_BAD_UTF8_ERROR`: the subject is not valid UTF-8.
    BadUtf8,
    /// `PREG_BAD_UTF8_OFFSET_ERROR`: the offset is inside a UTF-8 character.
    BadUtf8Offset,
    /// `PREG_JIT_STACKLIMIT_ERROR`: the JIT stack ran out.
    JitStackLimit,
}

impl PregError {
    /// The value of `preg_last_error()` (`PREG_*_ERROR`).
    pub fn code(self) -> i64 {
        self as i64
    }

    /// `preg_last_error_msg()`.
    pub fn message(self) -> &'static str {
        match self {
            PregError::None => "No error",
            PregError::Internal => "Internal error",
            PregError::BacktrackLimit => "Backtrack limit exhausted",
            PregError::RecursionLimit => "Recursion limit exhausted",
            PregError::BadUtf8 => "Malformed UTF-8 characters, possibly incorrectly encoded",
            PregError::BadUtf8Offset => "The offset did not correspond to the beginning of a valid UTF-8 code point",
            PregError::JitStackLimit => "JIT stack limit exhausted",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => PregError::Internal,
            2 => PregError::BacktrackLimit,
            3 => PregError::RecursionLimit,
            4 => PregError::BadUtf8,
            5 => PregError::BadUtf8Offset,
            6 => PregError::JitStackLimit,
            _ => PregError::None,
        }
    }
}

/// A `ValueError`/`TypeError` thrown for an invalid argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgumentError {
    class: &'static str,
    message: String,
}

impl ArgumentError {
    fn value(message: String) -> Self {
        ArgumentError { class: "ValueError", message }
    }

    /// The PHP exception class.
    pub fn php_class(&self) -> &'static str {
        self.class
    }
}

impl fmt::Display for ArgumentError {
    /// Writes the message.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ArgumentError {}

/// What a `preg_*` call returned, with `preg_last_error()` and the last
/// warning it emitted (`"preg_match(): Compilation failed: ..."`).
#[derive(Debug, Clone, PartialEq)]
pub struct Preg<T> {
    /// The value the function returned.
    pub value: T,
    /// What `preg_last_error()` reports after the call.
    pub error: PregError,
    /// The last warning emitted, if any.
    pub warning: Option<Vec<u8>>,
}

/// A pattern that `pcre_get_compiled_regex_cache()` rejected: the warning
/// text, without the function name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileFailure {
    /// The warning text.
    pub message: Vec<u8>,
}


/// `PCRE2_UNSET`: an unset capture offset.
pub(crate) const UNSET: usize = usize::MAX;

/// What `preg_last_error()` returns. Calls that never reach a pattern (an
/// empty array of patterns or subjects) leave it as the previous call set
/// it.
static LAST_ERROR: AtomicU8 = AtomicU8::new(0);

/// Sets `preg_last_error()`, returning the value.
pub(crate) fn set_last_error(e: PregError) -> PregError {
    LAST_ERROR.store(e as u8, Ordering::Relaxed);
    e
}

/// `preg_last_error()`: the error of the last `preg_*` call that set one.
pub fn preg_last_error() -> PregError {
    PregError::from_u8(LAST_ERROR.load(Ordering::Relaxed))
}

/// `isspace()` in the C locale.
fn is_c_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

fn match_value(subject: &[u8], start: usize, end: usize, unmatched_as_null: bool) -> Value {
    if start == UNSET {
        if unmatched_as_null { Value::Null } else { Value::Str(Vec::new()) }
    } else {
        Value::Str(subject[start..end].to_vec())
    }
}

fn pair(value: Value, offset: i64) -> Value {
    let mut a = Array::new();
    a.push(value);
    a.push(Value::Int(offset));
    Value::Array(a)
}

/// `add_named()`: a matched group overwrites, an unmatched one only fills
/// a missing name.
fn add_named(out: &mut Array, name: &[u8], val: Value, unmatched: bool) {
    if !unmatched {
        out.update(Key::Str(name.to_vec()), val);
    } else {
        out.add(Key::Str(name.to_vec()), val);
    }
}

/// `add_offset_pair()`.
fn add_offset_pair(
    out: &mut Array,
    subject: &[u8],
    start: usize,
    end: usize,
    name: Option<&[u8]>,
    unmatched_as_null: bool,
) {
    let p = if start == UNSET {
        pair(if unmatched_as_null { Value::Null } else { Value::Str(Vec::new()) }, -1)
    } else {
        pair(Value::Str(subject[start..end].to_vec()), start as i64)
    };
    if let Some(name) = name {
        add_named(out, name, p.clone(), start == UNSET);
    }
    out.push(p);
}

fn warn(func: &str, failure: CompileFailure) -> Vec<u8> {
    let mut w = format!("{func}(): ").into_bytes();
    w.extend_from_slice(&failure.message);
    w
}

/// The result of [`preg_match`] and [`preg_match_all`]: the return value
/// (`Int` or `Bool(false)`) and `$matches` (`None` when the pattern did not
/// compile, which leaves `$matches` untouched).
#[derive(Debug, Clone, PartialEq)]
pub struct MatchResult {
    /// The return value: the match count, or `false`.
    pub result: Value,
    /// `$matches`, or `None` when the pattern did not compile.
    pub matches: Option<Array>,
}

/// `preg_get_backref()`: a `\n`, `$n` or `${n}` reference at `walk`; the
/// group number and the position after it.
fn get_backref(r: &[u8], walk: usize) -> Option<(usize, usize)> {
    let at = |i: usize| r.get(i).copied().unwrap_or(0);
    if at(walk + 1) == 0 {
        return None;
    }
    let mut w = walk;
    let mut in_brace = false;
    if at(w) == b'$' && at(w + 1) == b'{' {
        in_brace = true;
        w += 1;
    }
    w += 1;
    let mut backref;
    if at(w).is_ascii_digit() {
        backref = usize::from(at(w) - b'0');
        w += 1;
    } else {
        return None;
    }
    if at(w) != 0 && at(w).is_ascii_digit() {
        backref = backref * 10 + usize::from(at(w) - b'0');
        w += 1;
    }
    if in_brace {
        if at(w) != b'}' {
            return None;
        }
        w += 1;
    }
    Some((backref, w))
}

/// Expands a replacement template for one match (`php_pcre_replace_impl()`):
/// `ov` holds the pairs of the groups the match set.
fn expand_replacement(out: &mut Vec<u8>, replace: &[u8], subject: &[u8], ov: &[usize]) {
    let mut walk = 0;
    let mut walk_last = 0u8;
    while walk < replace.len() {
        let c = replace[walk];
        if c == b'\\' || c == b'$' {
            if walk_last == b'\\' {
                if let Some(last) = out.last_mut() {
                    *last = c;
                }
                walk += 1;
                walk_last = 0;
                continue;
            }
            if let Some((backref, next)) = get_backref(replace, walk) {
                if backref < ov.len() / 2 {
                    let (s, e) = (ov[2 * backref], ov[2 * backref + 1]);
                    if s != UNSET {
                        out.extend_from_slice(&subject[s..e]);
                    }
                }
                walk = next;
                continue;
            }
        }
        out.push(c);
        walk += 1;
        walk_last = c;
    }
}

/// A `string|array` argument of `preg_replace()`.
#[derive(Debug, Clone, PartialEq)]
pub enum StrOrArray<'a> {
    /// A string.
    Str(&'a [u8]),
    /// An array of strings, with their keys.
    Array(Vec<(Key, Vec<u8>)>),
}

/// What [`preg_replace`] returns: the result (`Str`, `Array` or `Null`) and
/// `$count`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplaceResult {
    /// The return value: a string, an array, or `null` on failure.
    pub result: Value,
    /// `$count`, the number of replacements.
    pub count: i64,
}

/// `preg_quote($str, $delimiter)`: only the first byte of the delimiter is
/// used.
pub fn preg_quote(s: &[u8], delimiter: Option<&[u8]>) -> Vec<u8> {
    let delim_char = delimiter.and_then(|d| d.first().copied()).unwrap_or(0);
    let mut out = Vec::with_capacity(s.len());
    for &c in s {
        match c {
            b'.' | b'\\' | b'+' | b'*' | b'?' | b'[' | b'^' | b']' | b'$' | b'(' | b')' | b'{' | b'}' | b'=' | b'!'
            | b'>' | b'<' | b'|' | b':' | b'-' | b'#' => {
                out.push(b'\\');
                out.push(c);
            }
            0 => out.extend_from_slice(b"\\000"),
            _ => {
                if c == delim_char {
                    out.push(b'\\');
                }
                out.push(c);
            }
        }
    }
    out
}

