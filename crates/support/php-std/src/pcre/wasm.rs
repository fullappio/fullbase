//! PCRE semantics on the `regex` crate, for the `wasm` feature.
//!
//! PCRE2's C sources cannot be built for `wasm32-unknown-unknown` (no
//! `ctype.h`, and `cc` cannot link a static archive into the target), so this
//! backend translates a PHP pattern to a `regex` pattern instead. It keeps
//! the `preg_*` API and the PHP value model of [`super`], but it is not
//! PCRE2: there are no backtracking or recursion limits, no JIT stack and no
//! per-process pattern cache. A pattern that uses a construct `regex` does
//! not have (the `U`, `n` and `r` modifiers, backreferences, lookaround)
//! fails to compile with an explicit [`CompileFailure`].
//!
//! Patterns without the `u` modifier are compiled with `(?-u)`, so classes,
//! `\b`, `\w`, `\s` and case folding are ASCII-only like PCRE2 without UTF
//! and UCP. Patterns with `u` keep the Unicode defaults of the `regex`
//! crate, matching PCRE2's `UTF | UCP` options.

use std::fmt;
use std::sync::{Arc, LazyLock};

use regex::bytes::{Captures as InnerCaptures, Regex as Inner};
use regex::Regex as CharClass;

use super::{
    ArgumentError, Array, CompileFailure, Key, MatchResult, Preg, PregError, ReplaceResult, StrOrArray,
    UNSET, Value, add_named, add_offset_pair, expand_replacement, is_c_space, match_value, preg_last_error,
    set_last_error, warn, PREG_OFFSET_CAPTURE, PREG_PATTERN_ORDER, PREG_SET_ORDER, PREG_SPLIT_DELIM_CAPTURE,
    PREG_SPLIT_NO_EMPTY, PREG_SPLIT_OFFSET_CAPTURE, PREG_UNMATCHED_AS_NULL,
};

/// The modifiers of a PHP pattern that this backend honours.
#[derive(Clone, Copy, Default)]
struct Modifiers {
    caseless: bool,
    multiline: bool,
    dotall: bool,
    extended: bool,
    anchored: bool,
    utf: bool,
}

/// A compiled PHP regular expression, delimiters and modifiers included.
pub struct Regex {
    inner: Inner,
    /// The `u` modifier: the subject must be valid UTF-8, as PCRE2 checks it.
    php_utf: bool,
    capture_count: u32,
    /// `A`: the match must start at the search offset.
    anchored: bool,
    /// Group number to name, for `$matches` keys.
    names: Vec<(usize, Vec<u8>)>,
}

impl fmt::Debug for Regex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Regex")
            .field("jit", &false)
            .field("utf", &self.php_utf)
            .field("capture_count", &self.capture_count)
            .finish_non_exhaustive()
    }
}

/// Parses the delimiters and modifiers of a PHP pattern, returning the
/// pattern body and what this backend can honour.
fn parse(regex: &[u8]) -> Result<(&[u8], Modifiers), CompileFailure> {
    let fail = |message: String| Err(CompileFailure { message: message.into_bytes() });
    let mut p = 0;
    while p < regex.len() && is_c_space(regex[p]) {
        p += 1;
    }
    if p >= regex.len() {
        return fail("Empty regular expression".into());
    }
    let delimiter = regex[p];
    p += 1;
    if delimiter.is_ascii_alphanumeric() || delimiter == b'\\' || delimiter == 0 {
        return fail("Delimiter must not be alphanumeric, backslash, or NUL byte".into());
    }
    let start_delimiter = delimiter;
    let end_delimiter = match delimiter {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        b'<' => b'>',
        d => d,
    };
    let mut pp = p;
    if start_delimiter == end_delimiter {
        while pp < regex.len() {
            if regex[pp] == b'\\' && pp + 1 < regex.len() {
                pp += 1;
            } else if regex[pp] == end_delimiter {
                break;
            }
            pp += 1;
        }
    } else {
        let mut brackets = 1;
        while pp < regex.len() {
            if regex[pp] == b'\\' && pp + 1 < regex.len() {
                pp += 1;
            } else if regex[pp] == end_delimiter {
                brackets -= 1;
                if brackets <= 0 {
                    break;
                }
            } else if regex[pp] == start_delimiter {
                brackets += 1;
            }
            pp += 1;
        }
    }
    if pp >= regex.len() {
        let mut message = if start_delimiter == end_delimiter {
            b"No ending delimiter '".to_vec()
        } else {
            b"No ending matching delimiter '".to_vec()
        };
        message.push(end_delimiter);
        message.extend_from_slice(b"' found");
        return Err(CompileFailure { message });
    }
    let mut modifiers = Modifiers::default();
    for &m in &regex[pp + 1..] {
        match m {
            b'i' => modifiers.caseless = true,
            b'm' => modifiers.multiline = true,
            b's' => modifiers.dotall = true,
            b'x' => modifiers.extended = true,
            b'A' => modifiers.anchored = true,
            b'u' => modifiers.utf = true,
            b'S' | b'X' | b' ' | b'\n' | b'\r' | b'D' | b'J' => {}
            b'U' | b'n' | b'r' => {
                return fail(format!(
                    "Compilation failed: the wasm regex fallback does not support the '{}' modifier",
                    char::from(m)
                ));
            }
            0 => return fail("NUL byte is not a valid modifier".into()),
            c => {
                let mut message = b"Unknown modifier '".to_vec();
                message.push(c);
                message.push(b'\'');
                return Err(CompileFailure { message });
            }
        }
    }
    Ok((&regex[p..pp], modifiers))
}

impl Regex {
    /// Compiles a PHP pattern with the `regex` crate.
    pub fn new(regex: &[u8]) -> Result<Regex, CompileFailure> {
        let (pattern, modifiers) = parse(regex)?;
        let pattern = std::str::from_utf8(pattern).map_err(|_| CompileFailure {
            message: b"Compilation failed: the wasm regex fallback needs a UTF-8 pattern".to_vec(),
        })?;
        let mut source = String::new();
        let mut flags = String::new();
        if modifiers.caseless {
            flags.push('i');
        }
        if modifiers.multiline {
            flags.push('m');
        }
        if modifiers.dotall {
            flags.push('s');
        }
        if modifiers.extended {
            flags.push('x');
        }
        if !flags.is_empty() {
            source.push_str("(?");
            source.push_str(&flags);
            source.push(')');
        }
        if !modifiers.utf {
            // PCRE2 without `u`: ASCII classes, `\b`, `\w` and `\s`, and
            // ASCII-only case folding.
            source.push_str("(?-u)");
        }
        source.push_str(pattern);
        let inner = Inner::new(&source).map_err(|e| CompileFailure {
            message: format!("Compilation failed: {e}").into_bytes(),
        })?;
        let names = inner
            .capture_names()
            .enumerate()
            .filter_map(|(group, name)| name.map(|name| (group, name.as_bytes().to_vec())))
            .collect();
        Ok(Regex {
            capture_count: (inner.captures_len() - 1) as u32,
            php_utf: modifiers.utf,
            anchored: modifiers.anchored,
            names,
            inner,
        })
    }

    /// The pattern compiled once and shared, as [`Regex::compiled`] does on
    /// the native backend. There is no PHP pattern cache here.
    pub fn compiled(regex: &[u8]) -> Result<Arc<Regex>, CompileFailure> {
        Regex::new(regex).map(Arc::new)
    }

    /// The number of capturing groups.
    pub fn capture_count(&self) -> u32 {
        self.capture_count
    }

    /// The match at or after `start`, or `None`. `A` patterns only match at
    /// `start`.
    fn captures_at<'s>(&self, subject: &'s [u8], start: usize) -> Option<Captures<'s>> {
        if self.php_utf && std::str::from_utf8(subject).is_err() {
            return None;
        }
        let caps = self.inner.captures_at(subject, start)?;
        let whole = caps.get(0)?;
        if self.anchored && whole.start() != start {
            return None;
        }
        Some(Captures::new(subject, &caps))
    }

    /// `preg_match($regex, $subject, $matches) === 1`: the groups of the
    /// first match.
    pub fn captures<'s>(&self, subject: &'s [u8]) -> Option<Captures<'s>> {
        self.captures_at(subject, 0)
    }

    /// `preg_match($regex, $subject) === 1`.
    pub fn is_match(&self, subject: &[u8]) -> bool {
        self.captures_at(subject, 0).is_some()
    }

}

/// The groups of one match, as `preg_match()` puts them in `$matches`.
#[derive(Debug, Clone)]
pub struct Captures<'s> {
    subject: &'s [u8],
    offsets: Vec<Option<(usize, usize)>>,
}

impl<'s> Captures<'s> {
    fn new(subject: &'s [u8], caps: &InnerCaptures<'_>) -> Self {
        let mut offsets: Vec<Option<(usize, usize)>> = caps.iter().map(|m| m.map(|m| (m.start(), m.end()))).collect();
        let last = offsets.iter().rposition(Option::is_some).unwrap_or(0);
        offsets.truncate(last + 1);
        Captures { subject, offsets }
    }

    /// `$matches[$group]`: `None` when `$matches` has no such key; an unset
    /// group before it is `""`.
    pub fn get(&self, group: usize) -> Option<&'s [u8]> {
        match *self.offsets.get(group)? {
            Some((start, end)) => Some(&self.subject[start..end]),
            None => Some(&[]),
        }
    }

    /// `count($matches)` (without named groups).
    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    /// Always `false`: a match has at least the whole match.
    pub fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }
}

/// `preg_match($pattern, $subject, $matches, $flags, $offset)`.
pub fn preg_match(pattern: &[u8], subject: &[u8], flags: i64, offset: i64) -> Result<Preg<MatchResult>, ArgumentError> {
    match_impl("preg_match", pattern, subject, false, true, flags, offset)
}

/// `preg_match($pattern, $subject)`: `preg_match()` without `$matches`.
pub fn preg_match_bare(pattern: &[u8], subject: &[u8]) -> Result<Preg<Value>, ArgumentError> {
    match_impl("preg_match", pattern, subject, false, false, 0, 0).map(|p| Preg {
        value: p.value.result,
        error: p.error,
        warning: p.warning,
    })
}

/// `preg_match_all($pattern, $subject, $matches, $flags, $offset)`.
pub fn preg_match_all(
    pattern: &[u8],
    subject: &[u8],
    flags: i64,
    offset: i64,
) -> Result<Preg<MatchResult>, ArgumentError> {
    match_impl("preg_match_all", pattern, subject, true, true, flags, offset)
}

/// `php_do_pcre_match()` on the `regex` crate.
fn match_impl(
    func: &str,
    pattern: &[u8],
    subject: &[u8],
    global: bool,
    subpats: bool,
    flags: i64,
    start_offset: i64,
) -> Result<Preg<MatchResult>, ArgumentError> {
    let re = match Regex::new(pattern) {
        Ok(re) => re,
        Err(e) => {
            return Ok(Preg {
                value: MatchResult { result: Value::Bool(false), matches: None },
                error: set_last_error(PregError::Internal),
                warning: Some(warn(func, e)),
            });
        }
    };
    if start_offset == i64::MIN {
        return Err(ArgumentError::value(format!("{func}(): Argument #5 ($offset) must be greater than {}", i64::MIN)));
    }
    let mut matches = Array::new();
    let mut subpats_order = if global { PREG_PATTERN_ORDER } else { 0 };
    if flags != 0 {
        if flags & 0xff != 0 {
            subpats_order = flags & 0xff;
            if (global && !(PREG_PATTERN_ORDER..=PREG_SET_ORDER).contains(&subpats_order))
                || (!global && subpats_order != 0)
            {
                return Err(ArgumentError::value(format!("{func}(): Argument #4 ($flags) must be a PREG_* constant")));
            }
        }
    }
    let len = subject.len();
    let start = if start_offset < 0 {
        if start_offset.unsigned_abs() <= len as u64 { len - start_offset.unsigned_abs() as usize } else { 0 }
    } else {
        start_offset as usize
    };
    if start > len {
        return Ok(Preg {
            value: MatchResult { result: Value::Bool(false), matches: Some(matches) },
            error: set_last_error(PregError::Internal),
            warning: None,
        });
    }
    let mut error = set_last_error(PregError::None);
    let mut sets: Option<Vec<Array>> = if global && subpats_order == PREG_PATTERN_ORDER {
        Some(vec![Array::new(); re.capture_count as usize + 1])
    } else {
        None
    };
    let mut matched = 0i64;
    let mut position = start;
    while position <= len {
        let Some(caps) = re.captures_at(subject, position) else { break };
        let whole = caps.offsets[0].unwrap_or((position, position));
        matched += 1;
        if subpats {
            if let Some(sets) = sets.as_mut() {
                for (i, set) in sets.iter_mut().enumerate() {
                    let pair = caps.offsets.get(i).copied().flatten();
                    if flags & PREG_OFFSET_CAPTURE != 0 {
                        let (s, e) = pair.unwrap_or((UNSET, UNSET));
                        add_offset_pair(set, subject, s, e, None, flags & PREG_UNMATCHED_AS_NULL != 0);
                    } else {
                        let (s, e) = pair.unwrap_or((UNSET, UNSET));
                        set.push(match_value(subject, s, e, flags & PREG_UNMATCHED_AS_NULL != 0));
                    }
                }
            } else {
                let mut set = Array::new();
                re.populate_offsets(&mut set, subject, &caps.offsets, flags);
                matches.push(Value::Array(set));
            }
        }
        if !global {
            break;
        }
        // The next search starts at the end of this match. An empty match
        // advances by one character, as `preg_match_all()` does.
        position = if whole.1 > whole.0 {
            whole.1
        } else if whole.1 < len {
            next_unit_length(subject, whole.1, re.php_utf)
        } else {
            break;
        };
        if position > len {
            break;
        }
    }
    if let Some(sets) = sets {
        for (i, set) in sets.into_iter().enumerate() {
            if let Some((_, name)) = re.names.iter().find(|(group, _)| *group == i) {
                matches.update(Key::Str(name.clone()), Value::Array(set.clone()));
            }
            matches.push(Value::Array(set));
        }
    }
    if error == PregError::None {
        Ok(Preg { value: MatchResult { result: Value::Int(matched), matches: Some(matches) }, error, warning: None })
    } else {
        Ok(Preg { value: MatchResult { result: Value::Bool(false), matches: Some(matches) }, error, warning: None })
    }
}

impl Regex {
    /// `$matches` for one match, as `populate_subpat_array()` builds it.
    fn populate_offsets(&self, out: &mut Array, subject: &[u8], offsets: &[Option<(usize, usize)>], flags: i64) {
        let offset_capture = flags & PREG_OFFSET_CAPTURE != 0;
        let unmatched_as_null = flags & PREG_UNMATCHED_AS_NULL != 0;
        let mut count = offsets.len();
        while count > 1 && offsets[count - 1].is_none() {
            count -= 1;
        }
        for i in 0..count {
            let (start, end) = offsets[i].map_or((UNSET, UNSET), |(s, e)| (s, e));
            let value = match_value(subject, start, end, unmatched_as_null);
            if let Some((_, name)) = self.names.iter().find(|(group, _)| *group == i) {
                add_named(out, name, value.clone(), start == UNSET);
            }
            if offset_capture {
                add_offset_pair(out, subject, start, end, None, unmatched_as_null);
            } else {
                out.push(value);
            }
        }
        if unmatched_as_null {
            for _ in count..=self.capture_count as usize {
                if offset_capture {
                    add_offset_pair(out, subject, UNSET, UNSET, None, true);
                } else {
                    out.push(Value::Null);
                }
            }
        }
    }
}

/// `replace_impl` on the `regex` crate.
fn replace_impl(
    re: &Regex,
    subject: &[u8],
    replacement: &[u8],
    limit: i64,
    replace_count: &mut i64,
    error: &mut PregError,
) -> Option<Vec<u8>> {
    *error = set_last_error(PregError::None);
    if limit == 0 {
        return Some(subject.to_vec());
    }
    let mut out = Vec::with_capacity(subject.len());
    let mut last = 0usize;
    let mut replaced: i64 = 0;
    for caps in re.inner.captures_iter(subject) {
        if limit > 0 && replaced >= limit {
            break;
        }
        let Some(whole) = caps.get(0) else { break };
        out.extend_from_slice(&subject[last..whole.start()]);
        let mut ov = vec![UNSET; caps.len() * 2];
        for (i, m) in caps.iter().enumerate() {
            if let Some(m) = m {
                ov[2 * i] = m.start();
                ov[2 * i + 1] = m.end();
            }
        }
        expand_replacement(&mut out, replacement, subject, &ov);
        last = whole.end();
        replaced += 1;
        *replace_count += 1;
    }
    out.extend_from_slice(&subject[last..]);
    Some(out)
}

/// `preg_replace($pattern, $replacement, $subject, $limit, $count)`.
pub fn preg_replace(
    pattern: &StrOrArray<'_>,
    replacement: &StrOrArray<'_>,
    subject: &StrOrArray<'_>,
    limit: i64,
) -> Result<Preg<ReplaceResult>, ArgumentError> {
    if let (StrOrArray::Str(_), StrOrArray::Array(_)) = (pattern, replacement) {
        return Err(ArgumentError {
            class: "TypeError",
            message: "preg_replace(): Argument #1 ($pattern) must be of type array when argument #2 ($replacement) is an array, string given".into(),
        });
    }
    let mut error = preg_last_error();
    let mut warning = None;
    let mut count = 0i64;
    let in_subject =
        |subject: &[u8], count: &mut i64, error: &mut PregError, warning: &mut Option<Vec<u8>>| -> Option<Vec<u8>> {
            let mut current = subject.to_vec();
            let mut replace_idx = 0;
            let patterns: Vec<&[u8]> = match pattern {
                StrOrArray::Str(p) => vec![p],
                StrOrArray::Array(patterns) => patterns.iter().map(|(_, p)| p.as_slice()).collect(),
            };
            for p in patterns {
                let r: &[u8] = match replacement {
                    StrOrArray::Str(r) => r,
                    StrOrArray::Array(rs) => {
                        let r = rs.get(replace_idx).map_or(&[][..], |(_, r)| r.as_slice());
                        replace_idx += 1;
                        r
                    }
                };
                let re = match Regex::new(p) {
                    Ok(re) => re,
                    Err(e) => {
                        *error = PregError::Internal;
                        *warning = Some(warn("preg_replace", e));
                        return None;
                    }
                };
                current = replace_impl(&re, &current, r, limit, count, error)?;
            }
            Some(current)
        };
    let result = match subject {
        StrOrArray::Str(s) => match in_subject(s, &mut count, &mut error, &mut warning) {
            Some(r) => Value::Str(r),
            None => Value::Null,
        },
        StrOrArray::Array(entries) => {
            let mut out = Array::new();
            for (k, s) in entries {
                if let Some(r) = in_subject(s, &mut count, &mut error, &mut warning) {
                    out.update(k.clone(), Value::Str(r));
                }
            }
            Value::Array(out)
        }
    };
    Ok(Preg { value: ReplaceResult { result, count }, error, warning })
}

/// `preg_split($pattern, $subject, $limit, $flags)`.
pub fn preg_split(pattern: &[u8], subject: &[u8], limit: i64, flags: i64) -> Preg<Value> {
    let re = match Regex::new(pattern) {
        Ok(re) => re,
        Err(e) => {
            return Preg {
                value: Value::Bool(false),
                error: set_last_error(PregError::Internal),
                warning: Some(warn("preg_split", e)),
            };
        }
    };
    let no_empty = flags & PREG_SPLIT_NO_EMPTY != 0;
    let delim_capture = flags & PREG_SPLIT_DELIM_CAPTURE != 0;
    let offset_capture = flags & PREG_SPLIT_OFFSET_CAPTURE != 0;
    let mut out = Array::new();
    let len = subject.len();
    let mut last = 0usize;
    let mut remaining = limit;
    let piece = |out: &mut Array, s: usize, e: usize| {
        if offset_capture {
            add_offset_pair(out, subject, s, e, None, false);
        } else {
            out.push(match_value(subject, s, e, false));
        }
    };
    let run = match remaining {
        -1 | 0 => true,
        n if n <= 1 => false,
        _ => true,
    };
    if run {
        for caps in re.inner.captures_iter(subject) {
            let Some(whole) = caps.get(0) else { break };
            if !no_empty || whole.start() != last {
                piece(&mut out, last, whole.start());
                if remaining > 0 {
                    remaining -= 1;
                }
            }
            if delim_capture {
                for i in 1..caps.len() {
                    if let Some(m) = caps.get(i)
                        && (!no_empty || m.start() != m.end())
                    {
                        piece(&mut out, m.start(), m.end());
                    }
                }
            }
            last = whole.end();
            if remaining == 1 {
                break;
            }
        }
    }
    if !no_empty || last < len {
        piece(&mut out, last, len);
    }
    Preg { value: Value::Array(out), error: set_last_error(PregError::None), warning: None }
}

/// `ext/filter`'s `preg_match()`: the result is `None` when the pattern does
/// not compile, with the warning.
pub(crate) fn engine_match(func: &str, regex: &[u8], subject: &[u8]) -> (Option<bool>, Option<Vec<u8>>) {
    match Regex::new(regex) {
        Ok(re) => (Some(re.is_match(subject)), None),
        Err(e) => (None, Some(warn(func, e))),
    }
}

/// Whether `c` is in `\pL` or `\pN`.
pub(crate) fn is_letter_or_number(c: u32) -> bool {
    static CLASS: LazyLock<CharClass> = LazyLock::new(|| CharClass::new(r"\A[\p{L}\p{N}]\z").expect("class"));
    let Some(c) = char::from_u32(c) else { return false };
    let mut buf = [0u8; 4];
    CLASS.is_match(c.encode_utf8(&mut buf))
}

/// Advances one UTF-8 character when `utf`, one byte otherwise.
fn next_unit_length(subject: &[u8], at: usize, utf: bool) -> usize {
    if utf {
        let mut end = at + 1;
        while end < subject.len() && subject[end] & 0xc0 == 0x80 {
            end += 1;
        }
        end
    } else {
        at + 1
    }
}